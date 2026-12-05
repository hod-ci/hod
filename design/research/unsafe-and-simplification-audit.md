# Unsafe Rust and simplification audit (2026-12-04)

Read-only audit of the Rust workspace at `047a517` (plus the Go `celcheck/` module). Every finding below survived a separate verifier pass; where a verifier corrected a line number, a severity or a code sketch, this report uses the corrected version. Line numbers were spot-checked against the tree on 2026-12-04.

## 1. Summary

**Unsafe Rust.** 15 `unsafe` blocks and 1 hand-written `unsafe extern "C"` block, in 5 crates (hod-server, hod-executor, hod-runner, hod-egress-guard, hod-cel). All 15 blocks are memory-sound. Three sites carry a real hazard that is not memory UB:

| Severity | Count | Sites |
|---|---|---|
| Medium | 2 | `hod-cel` precompiled-module cache trusts any file at a predictable path (check.rs:252); `hod-executor` `finish()` SIGKILLs stale process groups after PID reuse (host.rs:409) |
| Low | 14 | everything else, including the `kill(-pgid)` guards, missing SAFETY comments and swaps to safe wrappers |

The other 15 crates have no unsafe code, and nothing stops it being added. No crate has `#![forbid(unsafe_code)]` and the workspace enables no unsafe-related lint besides `unsafe_op_in_unsafe_fn`.

**Simplifications.** 151 distinct proposals kept (after merging two that were found twice), 14 refuted. Two of the kept ones are real bugs found while looking for simplifications (hod-oci unpack, hod-log `CSI s`). Two more are latent bugs (Docker cleanup by PID only, `interface_in` underflow).

**Do these first:**

1. **hod-oci `unpack` can create directories outside the unpack dir** (`crates/hod-oci/src/artifact.rs:236-272`). `create_dir_all` runs before `refuse_through_link`, so a hostile artifact with a `..` symlink chain makes empty directories above the target before it is rejected. Check first, create second; add the test case. Small. Done (5cefdee).
2. **hod-cel module cache** (`crates/hod-cel/src/check.rs:212-252`). `Module::deserialize_file` runs any file at a predictable path as native code, and nothing checks owner, mode or symlinks. Write the cache 0600 with `create_new` + `sync_all`, refuse files not owned by the euid or world-writable, and rewrite the SAFETY comment. Mind umask 002: the existing files here are 0664, so a naive `mode & 0o022` check would recompile forever. Small. Done (55e197a): opened without following links and loaded through the same file, only if owned by the euid and not group- or world-writable; modules left 0664 by the old writer are compiled once more and saved 0600 (review fix).
3. **hod-log `CSI s` never saves the cursor** (`crates/hod-log/src/perform.rs:108`). vte always passes at least one param, so `params.is_empty()` never matches; the same mistake makes the `sgr` empty-params branch dead (`sgr.rs:48-56`). Fix the guard in its own commit with a test. Small. Done (d768df5).
4. **Lint config.** `#![forbid(unsafe_code)]` in the 15 crates without unsafe, `clippy::undocumented_unsafe_blocks` and `multiple_unsafe_ops_per_block` workspace-wide, a SAFETY comment on `proxy.rs:104`. Small. Done as workspace `unsafe_code = "deny"` plus the two clippy lints, not per-crate `forbid` (e8200e1).
5. **Process cleanup by number** (`crates/hod-executor/src/host.rs:387-413`, `docker.rs:146-162`, `docker.rs:232-238`). Stop tracking a step's process group as soon as it is empty, so `finish()` can't SIGKILL a recycled group; add the host label to the Docker `sh.hod.pid` filters so runners with the same PID on one daemon (containers are often PID 1) don't remove each other's containers. Small. Done (a89ab4a, 34e7cdc).

## 2. Unsafe Rust

Status: every site below is done. The hod-cel module cache keeps its unsafe load, now checked (55e197a); the system calls go through rustix's safe wrappers (hod-executor 3549098, hod-runner 7834761, hod-server 4325059, hod-egress-guard e5b7ca5, review fixes 9325d7d), and the lints are on (e8200e1). The tables and paragraphs keep the audit's view of `047a517`.

### All sites

| Site | Call | Sound? | SAFETY comment? | Safe alternative | Severity |
|---|---|---|---|---|---|
| `crates/hod-server/src/limits.rs:162` | `libc::getrlimit(RLIMIT_NOFILE)` | yes | yes | rustix `process::getrlimit` (rustix 1.1.6 already in Cargo.lock, needs a direct dep) | low |
| `crates/hod-server/src/limits.rs:172` | `libc::setrlimit(RLIMIT_NOFILE)` | yes | yes | rustix `process::setrlimit` | low |
| `crates/hod-server/src/secrets.rs:439` | `prctl(PR_SET_DUMPABLE, 0)` | yes (varargs passed as `c_int`, harmless) | yes, slightly imprecise | rustix `set_dumpable_behavior` | low |
| `crates/hod-runner/src/main.rs:40` | `prctl(PR_SET_DUMPABLE, 0)` (copy of the server's) | yes | yes, same wording | same | low |
| `crates/hod-egress-guard/src/proxy.rs:104` | `mem::zeroed::<sockaddr_in>()` | yes | **no** | struct literal, or rustix (see 108) | low |
| `crates/hod-egress-guard/src/proxy.rs:108` | `getsockopt(SOL_IP, SO_ORIGINAL_DST)` | yes | yes | `rustix::net::sockopt::ip_original_dst`, or socket2 `original_dst_v4` | low |
| `crates/hod-executor/src/host.rs:32` | `kill(-pgid, sig)` in `signal_group` | yes; no guard for pgid 0/1 | yes, states an unchecked invariant | nix `killpg` (nix 0.31.4 already in lock via ctrlc); keep a `pgid > 1` guard either way | low (verifier lowered from medium) |
| `crates/hod-executor/src/host.rs:409-413` | `finish()` → `signal_group(g, SIGKILL)` on every pgid the job ever had | memory-sound; PID-reuse race | n/a | drop empty groups after each step (see below) | **medium** |
| `crates/hod-executor/src/host.rs:529` | `kill(child, 0)` in a test | yes | yes | `crate::process_alive(child)` | low |
| `crates/hod-executor/src/lib.rs:43` | `kill(pid, 0)` in `process_alive` | yes, `pid <= 0` guarded | yes | nix `kill(Pid, None)` | low |
| `crates/hod-executor/src/lib.rs:957` | `kill(pid, sig)` in a test | yes | yes | route through `host::signal_group` (make it `pub(crate)`) | low |
| `crates/hod-executor/src/docker.rs:75` | `gethostname` | yes | yes, brief | `/proc/sys/kernel/hostname` on Linux | low |
| `crates/hod-executor/src/docker.rs:1299` | `(libc_getuid(), libc_getgid())` | yes | yes | `libc::getuid()/getgid()` | low |
| `crates/hod-executor/src/docker.rs:1325-1331` | hand-written `unsafe extern "C" { fn getuid() -> u32; ... }` | yes today (`uid_t` is u32 on every target) | n/a | delete; libc is already a dependency | low |
| `crates/hod-runner/src/assignment.rs:876` | `kill(-pgid, sig)` in `Group::signal` | yes; SIGKILL after reaping the leader can race PID reuse | yes, invariant not what protects two call sites | rustix `kill_process_group` (needs direct dep) | low (verifier lowered from medium) |
| `crates/hod-runner/src/assignment.rs:1094` | `kill(pid, 0)` in a test | yes | yes | read `/proc/<pid>/stat` on Linux | low |
| `crates/hod-cel/src/check.rs:252` | `Module::deserialize_file` | yes only if the file is one Hod wrote; nothing checks that | yes, overstated | none in wasmtime; enforce the precondition | **medium** |
| `crates/hod-cel/src/check.rs:229-231` | (writer for the above) predictable temp name, follows symlinks, no fsync | n/a | n/a | `File::create_new` + `sync_all` | low |

### Per site

**hod-server `raise_nofile` (limits.rs:156-177).** Both calls take a pointer to a live, initialised local, check the return code and update state only on success; the `usize` conversion and `saturating_sub(..).max(1)` can't misbehave. hod-server spawns no long-lived children, so the raised soft limit leaking to `select()`-based children (the reason Go restores it) doesn't apply. Optional: replace both calls with rustix (`process` feature). Replacing only `getrlimit` leaves an unsafe block in the function. With rustix, RLIM_INFINITY becomes `None`, so the `rlim_cur < rlim_max` comparison and the `usize` mapping (None → `usize::MAX`) need rewriting. rustix's `getrlimit` can't fail, so the early `return want` disappears; log `setrlimit` errors at debug.

**`prctl(PR_SET_DUMPABLE, 0)` (hod-server secrets.rs:437-442, hod-runner main.rs:38-43).** No pointers, errno read immediately, process-wide effect, both callers run it before any secret arrives and fail closed. The only nit: the variadic zeros go in as `c_int` while glibc reads `unsigned long`; on x86_64/aarch64 that is harmless and the kernel only reads arg2. Optionally cast to `c_ulong` and reword both SAFETY comments ("reads only arg2; no pointers"). Keep the two copies: the runner must not link server crates.

**egress-guard `original_dst` (proxy.rs:102-122).** Sound: the fd is borrowed from `&TcpStream`, the buffer is the exact size, failure maps to `None`. The local `const SO_ORIGINAL_DST = 80` duplicates `libc::SO_ORIGINAL_DST`. Best: `rustix::net::sockopt::ip_original_dst(conn).ok()` (needs rustix as a direct dep with `net`), which removes both blocks and the crate's only libc use. Minimum: add a SAFETY comment on line 104, or replace `mem::zeroed()` with a `sockaddr_in { sin_family: 0, sin_port: 0, sin_addr: in_addr { s_addr: 0 }, sin_zero: [0; 8] }` literal.

**hod-executor `signal_group` (host.rs:22-36).** `kill(0, sig)` would signal our own group and `kill(-1, sig)` every process we may signal. Today the value is always a `Child::id()` (≥ 2), so both are unreachable, but the function takes a bare `u32` and is the single funnel for all process-group signalling. Add `if pgid <= 1 { return; }` next to the range check and make the SAFETY comment say what is checked. Trivial.

**hod-executor `finish()` PID reuse (host.rs:387, 409-413).** `self.groups` keeps the pgid of every step the job ran, and `finish()` SIGKILLs them all. A step's group number is free once its members exit; if the kernel recycles it as a new group leader during a long job, `finish()` kills an unrelated group. The originally proposed session-ID filter is weaker than claimed: in `hod local run` the terminal's other jobs share hod's session. Corrected proposal: right after `stream()` returns in `HostEnv::run`, keep the pgid only if some process still has that pgrp (`processes().iter().any(|p| p.pgrp == g)`). An empty group can never come back as this step's group, which closes the race for the common case. For groups with leftovers, an optional extra filter on session ID (field 6 of `/proc/<pid>/stat`) narrows it further; document that a scan-to-kill window remains. Small.

**hod-executor `process_alive` and the two test kills (lib.rs:35-51, host.rs:527-532, lib.rs:945-958).** `process_alive` is correctly guarded and treats EPERM as alive; PID reuse fails safe (cleanup skipped). The host.rs test can call `crate::process_alive(child)` and lose its unsafe block. The lib.rs test signals the PID, not the group, so `sleep 30` survives as an orphan holding the pipes: spawn it with `process_group(0)` and use `crate::host::signal_group` (make it `pub(crate)`). nix is only transitive here, so don't add it just for tests.

**hod-executor `gethostname` (docker.rs:73-81).** Sound and bounds-safe. On Linux `/proc/sys/kernel/hostname` gives the same UTS name without unsafe; keep the libc path elsewhere. Related correctness bug (verifier rated it medium): `remove_own_containers` (docker.rs:146-162) and `own_containers` (232-238) filter on `sh.hod.pid=<pid>` only, while `remove_orphans` (170) also filters on the host label. Two runners with the same PID on one daemon, or two hosts sharing a daemon, remove each other's containers, volumes and networks on cancel. Add `--filter label=<host_label()>` to both.

**hod-executor `getuid/getgid` (docker.rs:1296-1331).** The crate already depends on libc and calls `libc::gethostname` and `libc::kill`, so the hand-written `extern` block is a second, unchecked FFI declaration with a hard-coded `u32`. Delete lines 1325-1331 and call `unsafe { (libc::getuid(), libc::getgid()) }` with the existing SAFETY comment. (A `safe fn` in an `unsafe extern` block also works under edition 2024, but libc's declarations carry the per-platform types.) Trivial.

**hod-runner `Group::signal` (assignment.rs:872-879).** Sound. In the `Done` (424-427) and `None` (433-436) arms, `child.wait().await` reaps the leader before `group.signal(SIGKILL)`, so the "can't be reused" invariant in the SAFETY comment is not what protects those two call sites. The window is microseconds and pid_max is large, so this is theoretical. Fixes: signal before reaping in the `Done` arm (check no `Drop` in the job process needs to run after JobDone), tighten the filter to `p > 1`, and extend the SAFETY comment. rustix `kill_process_group` would remove the block but needs a direct dependency.

**hod-runner test `alive` (assignment.rs:1092-1100).** Sound; signal 0 delivers nothing. Leave it, or read `/proc/<pid>/stat` on Linux with a `cfg(not(linux))` fallback. Low priority.

**hod-cel precompiled-module cache (check.rs:199-306).** wasmtime 50 documents two preconditions for `Module::deserialize_file`: the bytes must come from wasmtime (otherwise "arbitrary code execution"), and the mapped file must not change. Hod's own writer meets the second (temp file plus rename). Nothing enforces the first: the path is predictable (`celcheck-<16 hex>.cwasm`, a non-secret hash), the directory can be overridden by `HOD_CELCHECK_CACHE`/`HOD_CACHE_DIR`/`XDG_CACHE_HOME`, `create_dir_all` uses the default mode, and nothing checks owner, mode or symlinks. With a shared or group-writable cache dir another user can plant native code that runs as hod (or as the server, which keeps one module per blocking thread). Not exploitable in the default setup (private home or the server-only volume), but the SAFETY comment states unchecked facts.

Corrected proposal (the verifier rejected the first draft because it would refuse every file under umask 002, the Ubuntu default; this machine's cache is 0775 with 0664 files, and each refusal costs ~20 CPU-seconds of recompiling):
- Write the temp file with `OpenOptionsExt::mode(0o600)` and `create_new`, then `write_all` + `sync_all` + rename (this also fixes the check.rs:229 finding: a predictable temp name that `fs::write` would follow through a planted symlink, and no fsync before rename). Remove a stale temp file of a reused PID first. Optionally add a thread id to the temp name.
- Create the directory with `DirBuilderExt::mode(0o700)`.
- Before loading, `symlink_metadata` the dir and the file: refuse symlinks, files not owned by the euid (`libc::geteuid()`; libc is a workspace dependency), and world-writable (`0o002`) modes. For group-writable legacy files, refuse once and rewrite them as 0600.
- Keep `deserialize_file` (mmap, shared page cache). Reading the 38 MB module into each per-thread `Module` would cost memory.
- Rewrite the SAFETY comment to name both preconditions and the check that enforces the first.

### Lint configuration

`Cargo.toml:155-157` sets only `missing_docs` and `unsafe_op_in_unsafe_fn = "deny"`; clippy.toml has nothing on unsafe. Recommended:

1. `#![forbid(unsafe_code)]` at the crate root of the 15 crates with none: hod, hod-api, hod-auth, hod-client-ip, hod-egress, hod-engine, hod-forge, hod-git, hod-log, hod-oci, hod-pipeline, hod-proto, hod-runner-proto, hod-store, hod-tls. The generated code (buffa for hod-proto, connect for hod-runner-proto) contains no unsafe. `unsafe_code` does not fire for unsafe inside other crates' macros (`tokio::pin!`, derives), so `forbid` won't break those crates. hod-proto and hod-runner-proto don't have `[lints] workspace = true`, so they need the attribute in source, not a workspace lint.
2. Optionally `[workspace.lints.rust] unsafe_code = "deny"` with `#[allow(unsafe_code)]` on the ~13 functions that need it, so every site is greppable. Use `deny`, not `forbid`, so the local allows work. `unsafe extern` blocks are not flagged, so docker.rs:1326 needs no allow (and goes away anyway).
3. `[workspace.lints.clippy] undocumented_unsafe_blocks = "warn"` and `multiple_unsafe_ops_per_block = "warn"`. The first would flag proxy.rs:104 today; the second docker.rs:1299 (until it moves to libc, where it still has two calls: split or allow).

## 3. Simplifications

Severity is the verifier's corrected rating. "Safe because" is the behaviour argument the verifiers checked. Within each crate: severity, then effort.

The proposals are applied in stages, one crate or slice at a time (2026-12-05 on). A `Status:` line records the outcome: done (commit), dropped (reason, also listed in section 4) or skipped. Skipped means a low that saves fewer than 3 lines and removes no trap. A proposal without a status line is still open.

### hod-oci

**H1. `unpack`: check for links before `create_dir_all` (bug)** — high, small. `crates/hod-oci/src/artifact.rs:236-272`.
Now: the Regular (238-242) and Symlink (265-269) arms call `create_dir_all(parent)` before `refuse_through_link`. With entries `a/l -> ..`, `out -> a/l/..` (both pass the lexical `inside()` check; `through_link` only runs after the loop) and then `out/evil/f`, `create_dir_all` makes `<parent of dir>/evil` before the entry is refused. The Directory arm already checks first.
Change: one helper `make_parents(dir, path, to)` that runs `refuse_through_link` then `create_dir_all`, called from both arms; use the existing `is_link` inside `refuse_through_link` (296). Extend `unpacking_refuses_link_chains` with that entry list and assert `!base.join("evil").exists()`.
Safe because: when no existing prefix is a link, the check gives the same answer before or after creating real directories, so success paths are unchanged; failing inputs fail earlier with the same `Entry` error.
Status: done (5cefdee).

**H2. `open()` returns the `RegistryAuth` it computed** — low, small. `crates/hod-oci/src/registry.rs:161-173`.
Now: `open` builds `self.auths.get(registry)`, uses it and drops it; `tags` (181), `digest` (218), `manifest` (277), `attach` (350) and `pin_image` (431) rebuild it.
Change: return `(Client, RegistryAuth)`; make `manifest` a free fn `(client, auth, r, media_type, want)` and update both callers (`pull`, `bundles` at 398).
Safe because: `Auths` is immutable and every reference in a method has the same host.
Status: skipped (about 2 lines saved, for a changed `open` signature and a free `manifest`).

**H3. `Ref::parse` calls `Prefixes::repository`** — low, trivial. `crates/hod-oci/src/reference.rs:125-129` (finding cited 291; corrected).
Change: `let repository = prefixes.repository(name).ok_or_else(|| bad(Reason::NoHost))?;`; optionally `ok_or_else` on 123-124 and inline the private `find`.
Safe because: identical computation; tests cover all three arms.
Status: done (df4d485).

**H4. One constant for the Sigstore bundle media type** — low, trivial. `crates/hod-oci/src/signature.rs:38`, `registry.rs:21`.
Change: keep `pub const BUNDLE_TYPE` in signature.rs (registry.rs already imports `signature::PREDICATE_TYPE`) and use or re-export it in registry.rs. Move the stray `use sha2::Digest as _;` (signature.rs:142) to the import block.
Status: done (79ab633).

**H5. `reference()` → `tagged()` / `pinned()`** — low, trivial. `crates/hod-oci/src/registry.rs:474-481`.
Now: two `Option`s with a dead `(None, None)` arm. All 9 call sites pass exactly one `Some` (4 tags: 179, 215, 234, 348; 5 digests: 256, 300, 333, 384, 397).
Status: done (57d856f).

### hod-log

**L1. `CSI s` never saves the cursor; dead empty-params branch in `sgr` (bug)** — high, small. `crates/hod-log/src/perform.rs:108`, `sgr.rs:48-56`.
Now: vte 0.15 always pushes at least one param before `csi_dispatch` (or sets `ignore`, which returns early at perform.rs:59-62). So `'s' if params.is_empty()` never matches and bare `CSI s` is counted as ignored, contrary to lib.rs:160 and screen.rs:279; and the `params.is_empty()` branch in `sgr` duplicates the `0 =>` arm and never runs.
Change: (a) delete sgr.rs:48-56 and name the reset `fn reset_pen`; optionally `if let Some(c) = extended(..)` in the 38/48 arms. (b) In its own commit with a test: `'s' if params.len() == 1 && params.iter().next().is_some_and(|p| p[0] == 0) => c.save_cursor()` (rejects DECSLRM `CSI l;r s`). Test `\x1b[s ... \x1b[u` restores and `\x1b[1;5s` stays ignored.
Safe because: (a) removes unreachable code; (b) is an intended fix.
Status: done (d768df5).

**L2. `Cell` as named fields, drop the width** — medium, small. `crates/hod-log/src/lib.rs:112-126`.
Now: `struct Cell(char, u16, u8, Option<Box<str>>)`, read through `.0/.1/.3`; the `u8` width is written in five places and read only in `is_continuation`.
Change: `struct Cell { ch, style, marks }`, `const CONTINUATION: char = '\0'`, `is_continuation` checks `ch` only.
Safe because: no cell other than a continuation can hold `'\0'` (`print` maps controls to U+FFFD; `put` and `deserialize` treat width-0 chars as combining marks); `Cell` is never serialized directly.
Status: done (7db7ace), with a `continuation` flag instead of `'\0'`; the saved state is pinned by a snapshot taken before (5c971f8).

**L3. One `runs()` helper for `to_row` and `cells::serialize`** — medium (verifier: low), trivial. `crates/hod-log/src/lib.rs:488-503`, `636-646`.
Same loop twice (skip continuations, merge by style, append marks). Output and saved format are byte-identical.
Status: done (2647a34).

**L4. `Cell::push_mark`** — low, trivial. `crates/hod-log/src/screen.rs:73-78`, `lib.rs:657-660`.
Change: one method that appends a mark under `MAX_COMBINING` (move the const to lib.rs); `deserialize` gains the cap, which real saved state never hits.
Status: skipped (about 0 lines saved; the cap it adds to `deserialize` is never hit).

### hod-cel

**C1. One child visitor for `walk` and `renames`** — medium, small. `crates/hod-cel/src/refs.rs:171-198`, `274-301`.
Now: identical List/Map/Struct/Comprehension arms and Call recursion, including the comprehension scope push/truncate.
Change: `fn each_child(e, scope, f: &mut dyn FnMut(&IdedExpr, &mut Vec<String>))`. Write the Call children as `c.target.as_deref().into_iter().chain(&c.args)` (target is `Option<Box<IdedExpr>>`, so the draft's `.iter().chain` doesn't compile). In `walk`, only a `Select` whose `global()` is `None` and a `changed()` call fall through to `each_child`; the special cases keep their early returns.
Safe because: same children, same order, same scope handling; the refs.rs tests cover shadowing in comprehensions and `cel.bind`.
Status: done (eb312fe).

**C2. Use `index_of` in `walk` and `renames`** — low, trivial. `crates/hod-cel/src/refs.rs:148-152`, `261-264`.
Change: `index_of(c, scope, |x, s| global(x, s).filter(|g| matches!(*g, "jobs"|"matrix"|"steps"|"inputs")))`; `renames` uses the same form `named_ref` already does (73-76) and keeps `c.args[1].id`.
Status: done (0bedb82).

**C3. `env_path` helper** — low, trivial. `crates/hod-cel/src/check.rs:287-306`.
One `fn env_path(k) -> Option<PathBuf>` for the five non-empty env lookups. Same order and laziness. Also add `LOCALAPPDATA` to `cache_dir`'s doc comment.
Status: done (01eb9a3).

(The two hod-cel cache findings are in section 2.)

### hod-executor

**E1. `start_daemon` uses `running()` and `last_lines()`** — medium, trivial. `crates/hod-executor/src/docker.rs:513-541`.
Make `Docker::running` and `Docker::last_lines` in docker/gateway.rs:223-240 `pub(super)` and write the wait as `while self.output(&[.. "version"]).is_err() { if !self.running(..) || now >= deadline { return Err(..) } sleep(200ms) }`. Same commands, order and error text.
Status: done (b07fb82).

**E2. One teardown path in `Docker::start`** — medium, medium. `crates/hod-executor/src/docker.rs:631-771`, `1311-1315`.
Now: five hand-written cleanup sequences, and `Container::finish` repeats the last one.
Change: `fn remove_job(&self, name, res: &mut Resources)` (services, then `rm --force --volumes name`, then `res.remove`); move the fallible body into `start_in(...) -> Result<Container, Error>` that ends with `resources: std::mem::take(res)`. Don't build the result with `..parts` struct update: `Container` implements `Drop` (E0509).
Safe because: `Services::remove` and `Resources::remove` are idempotent; on the early paths the only new effect is one ignored `docker rm` of a name `remove_leftovers` already removed.
Status: done (4215b16). A fake docker (da59f6c) logged the commands of each failure path before and after: the same, but for one more `docker rm` of the job container when anything before it fails (its network here; also its guard or Docker daemon, which the fake doesn't cover), a no-op on a missing name. A daemon or service container whose `docker run` fails after creating it is now recorded first, so it is removed too.

**E3. `rm_containers_matching(filter)`** — medium (verifier: low), small. `crates/hod-executor/src/docker.rs:592-600`, `146-154`, `docker/services.rs:422-430`.
One helper for `ps --all --quiet --filter` then `rm --force --volumes <ids>` (skipped when empty). Use it in `stop_step`, `remove_services_of`, `remove_own_containers`. Leave the single-name `rm` calls alone; keep `own_containers()` (used at 220).
Status: done (1f76a9b), for `stop_step`, `remove_services_of` and `remove_own_containers`, each keeping its own filter.

**E4. `write_0400` helper** — low, trivial. `crates/hod-executor/src/host.rs:192-208`, `233-250`.
Same remove/create_new/mode 0400/write in `HostIdentity::write` and `WrittenSecrets::write`; cleanup and error mapping stay at the call sites.
Status: done (b9ce471).

**E5. `copy_in` uses the cached `user()`** — low, trivial. `crates/hod-executor/src/docker.rs:1249-1253`.
Saves a `docker exec` per dependency-cache restore. Also drop the extra `.trim()`s in `user()` (826-827) and `base_path` (1225-1229): `output()` already trims.
Status: done (f2a81a0).

**E6. `remove_orphans` table holds list command and ID template** — low, trivial. `crates/hod-executor/src/docker.rs:173-191`.
Replace the `kind` string `match` (whose `_` arm would run `volume ls` on a typo) with `(list, id, rm)` tuples.
Status: done (6bf1593).

**E7. `stream()` without boxed readers** — low, trivial. `crates/hod-executor/src/lib.rs:655-671`.
A nested `fn read_into(r: impl Read + Send + 'static, mask, tx)` called for stdout and stderr; the original `tx` still moves into the wait thread.
Status: done (527abda).

**E8. Share `INTERRUPT_GRACE`** — low, trivial. `crates/hod-executor/src/docker.rs:604`, `host.rs:134`.
Make it `pub(crate)` and use it in `stop_step` instead of `from_secs(10)`; host.rs:122-124 already says the host does it "as Docker does".
Status: done (1b4d5f9).

(The getuid/getgid `extern` block is in section 2.)

### hod-engine

**N1. `run_step` becomes a `JobRun` method** — medium, small. `crates/hod-engine/src/job.rs:1477-1496`.
Now: 17 parameters with `#[allow(clippy::too_many_arguments)]`; both callers (steps() 877-895, posts() 1026-1044) pass the same nine JobRun fields.
Change: `fn run_step(&self, i, index, step_env, inputs, post, collected, env, deps)`, borrowing `exports`/`files` inside with `.borrow()`. Drop the allow. `index` stays a parameter (posts number from `steps.len()+k+1`).
Status: done (5f851b0), from 17 parameters to 9; the `too_many_arguments` allow stays, with a reason, since dropping it would mean rewriting 14 early returns.

**N2. Drop `JobRun`'s RefCells and the `started` vector** — medium, small. `crates/hod-engine/src/job.rs:821-833`.
`run` is a single-threaded local; `started[i]` is only ever set beside `gated[i] = Some(..)`. `steps()`/`read_outputs()` take `&mut self`; `posts()` matches `&self.gated[i]` directly (no clone); `store_files()` filters on `gated[i].is_some()`.
Status: done (5f851b0); nothing in job.rs awaits, so `&mut self` replaces the RefCells.

**N3. One `own_outputs` helper** — medium, small. `crates/hod-engine/src/job.rs:1084-1094`, `1566-1576`.
`read_outputs` and `run_step` must agree on where a step's outputs are (the cache stores what `read_outputs` reads back). Return `(Beneath, declared, Option<exports dir>)` from one function; name it so the local in `run_step` doesn't shadow it.
Status: done (45d8a71) as `step_outputs`, doc fix 7867545; a second `hod local run` hit the step cache.

**N4. Shared `inputs_json` / `input_vars`** — medium, small. `crates/hod-engine/src/guard.rs:59-73` (finding cited 237; corrected), `component.rs:168-193`.
Guards get inputs "as a component's" (guard.rs:5), so build both from one place. Use `&[(String, String, String)]` (the `StepInput` alias is private to job.rs). serde_json has no `preserve_order` anywhere, so key order is unchanged.
Status: done (6cf692b).

**N5. `Fetcher` struct for `fetch`/`refresh`** — low, small. `crates/hod-engine/src/identity.rs:189-264`.
Bundle source, files, masker, job, step, shared; drop the tuple at 99-104 and the lint allow at 221. `source` and `masker` move in; only `files` and `shared` are Arc-cloned.
Status: done (048d838); its allow goes.

**N6. Collect exported files with `collect::<Result<..>>()`** — low, trivial. `crates/hod-engine/src/job.rs:1776-1797`.
`collected` always arrives as `Ok(vec![])`, so assigning the collected result is equivalent; same early stop.
Status: done (16d0152).

**N7. `Placement::Host if let Some(s) = ...find(..)`** — low, trivial. `crates/hod-engine/src/job.rs:93-111`.
One search instead of two, no unreachable `unwrap_or_default`.
Status: done (15a5180).

**N8. `hex::encode` for the three hand-rolled hex encoders** — low, trivial. `crates/hod-engine/src/dep_caches.rs:311-313`, `component.rs:85`, `job.rs:1955`.
Add `hex.workspace = true`. Lowercase two-digit output, so cache keys stay byte-identical.
Status: done (05ab40d); a temporary test matched the old encoders, and cache keys are unchanged.

**N9. Stray doc comments** — low, trivial. `crates/hod-engine/src/lib.rs:600` (leftover line in public `JobRequest`'s rustdoc), `job.rs:531` (second doc on `type Log`), `job.rs:1385-1387` (belongs on `fn gate`).
Status: done (539db45).

### hod-pipeline

**P1. One `Node::get`; stop deep-cloning YAML subtrees** — medium, small. `crates/hod-pipeline/src/compile/component.rs:127-194`.
Four copies of "find key in a map node" (group.rs:59-67, component.rs:127-136, steps.rs:16-20, template.rs:107-116, plus `mapping_has` at 454-457); component.rs's copy clones, so `uses_values` and `group_refs` clone whole `jobs:` subtrees to read scalars. Add `impl Node { pub fn get(&self, key) -> Option<&Node> }` in yaml.rs. In `uses_values` use small nested `fn`s, not closures (a closure can't return a borrow of its parameter).
Status: done (f11f617); the compiled output of a 60-pipeline corpus is unchanged.

**P2. `caller_parts` for template and group calls** — medium, small. `crates/hod-pipeline/src/compile/template.rs:235-249`, `group.rs:384-398`.
Same needs/matrix/`if:` code; one method next to `check_caller_needs`. Same diagnostics in the same order.
Status: done (035db2b).

**P3. `grant_secrets` merge helper** — low (verifier lowered), trivial. `crates/hod-pipeline/src/compile/steps.rs:227-243`.
`fn with_job_grants<T: Clone>(job, own: &mut Vec<T>, name)` for secrets and identities.
Status: done (35950c2).

**P4. `pos_of` for Location → Pos** — low, trivial. `jobs.rs:472, 491`, `steps.rs:245, 689`, `component.rs:1486`, `matrix.rs:303` (all under `crates/hod-pipeline/src/compile/`).
`fn pos_of(l: &ir::Location) -> Pos` next to `loc` in compile.rs; use `location.as_option().map_or(fallback, pos_of)`. `check_needs` (jobs.rs:598-610) also takes the file, so only its inner literal changes.
Status: done (14f2e82), at seven sites.

**P5. `with_inputs` calls `missing_input`** — low, trivial. `crates/hod-pipeline/src/compile/component.rs:1329-1338`.
Make template.rs:374 `pub(super)`.
Status: done (1ba84b6).

**P6. Flatten the local component load** — low, small. `crates/hod-pipeline/src/compile/component.rs:414-474`.
A let-else `read_component_yaml(dir, origin, path) -> Result<(String, String), String>` replaces three nested matches (same messages). Put the "has problems, reported in its component.yaml" text (written at 426, 470, 595) in one `has_problems` helper; keep the diagnostics-count check inline.
Status: done (91c85b8).

**P7. `redeclared_outputs` takes `&s.outputs` and `pos`** — low, trivial. `crates/hod-pipeline/src/compile/steps.rs:682-692`.
`s.location` is always `loc(n.pos)` there, so the rebuilt `Pos` always equals `at`.
Status: done (14f2e82).

**P8. `did_you_mean` helper** — low, trivial. `crates/hod-pipeline/src/compile/names.rs:16`.
Same `closest(..).map(|s| format!(" (did you mean {s:?}?)")).unwrap_or_default()` at 10 sites. Leave the 8 prefixed variants.
Status: done (e17dcf9).

**P9. Move `job_with`'s `steps` arm into `job_steps`** — medium (verifier), small. `crates/hod-pipeline/src/compile/jobs.rs:352-433`.
About 80 lines nested 9 deep. Don't use a closure capturing `&mut prior` (conflicts with `Scope::Job(.., Some(&prior))`); keep `declare_step` + `push` inline or use a free `add_step`. Duplicate `steps:` keys are refused earlier, so assigning `j.steps` is safe.
Status: done (56c6c12, doc fix f65c170).

**P10. `own_step` passes `&mut step.secrets`** — low, trivial. `crates/hod-pipeline/src/compile/jobs.rs:667-669`.
Status: skipped (2 lines, no trap).

**P11. Drop the bare block and temporary in `guards()`** — low, trivial. `crates/hod-pipeline/src/compile/guards.rs:57-72` (finding cited 238; corrected).
Status: done (edbadb2).

**P12. `cond_status` for job and step `if:`** — low, small. `crates/hod-pipeline/src/plan.rs:249-269`, `297-316`.
One helper returning `Option<(Status, String)>`; decide.rs:72-79 has different wording and stays.
Status: done (c01bf9c); decide.rs shares the "is false" reason through `if_false`.

**P13. `eval_in`: one `map_err`** — low, small. `crates/hod-pipeline/src/eval.rs:645-669`.
Build the error once with the message picked by a `match`; split the long format strings so rustfmt can format the block. Optional `eval_error` helper for the other literals (583, 612, 636).
Status: done (a7991db) as `EvalError::at`; a test of both missing-output messages followed (14fd84c).

**P14. Needs loop without the intermediate `Option<Status>`** — low, trivial. `crates/hod-pipeline/src/plan.rs:216-248`.
Hoist `!reads_results` to an `if` around the loop and test all-Skip, then Runtime, directly.
Status: done (4e5e0ff).

**P15. `result_value` / `map_value` helpers** — low, small. `crates/hod-pipeline/src/eval.rs:114-134`, `446-449`.
`result_value` must take any `IntoIterator<Item = (&String, &OutputValue)>`: step outputs are a BTreeMap, job outputs a HashMap.
Status: done (695c2e4); the generic part was already `outputs::to_cel_map`.

**P16. `FsFiles::kind` uses `executable()`** — low, trivial. `crates/hod-pipeline/src/files.rs:246-252`.
Status: done (a391d53).

**P17. `Diagnostics::add` via `add_in`; sort key without clones** — low, trivial. `crates/hod-pipeline/src/diag.rs:44-62`, `113-117`.
Key `(d.path.as_deref(), d.line, d.column)`: `None` already sorts first.
Status: done (e9196e3).

**P18. `vars()` copies runs as slices** — low, trivial. `crates/hod-pipeline/src/presets.rs:96-105`.
Pushing bytes `as char` garbles non-ASCII (`é` → `Ã©`); harmless today because only the `..` segment check reads it.
Status: done (2dcca95), with a test.

**P19. `ev.semver = semver(&ev.tag).into()`** — low, trivial. `crates/hod-pipeline/src/event.rs:17-20`.
buffa 0.9.2 has `From<Option<T>> for MessageField`. Drop the `MessageField` import.
Status: done (7f529d4).

**P20. One `offset_at` / `marker_pos`** — low, small. `crates/hod-pipeline/src/yaml.rs:68-72, 96-107, 138-153` (finding cited 485-541; corrected).
Shared by the test-only `byte_offset` and production `byte_at`, so `offsets_round_trip` then tests the production path.
Status: done (f6d28ae).

**P21. Fold `Pipeline::new` into `from_ir`** — low, trivial. `crates/hod-pipeline/src/eval.rs:209-230`.
`new` is `pub(crate)` with two callers (lib.rs:284, 298).
Status: done (ebf9565).

### hod-store

**S1. `try_lock_run` and `lock_run` share one row struct** — medium (verifier lowered from high), small. `crates/hod-store/src/runners/leases.rs:472-505`, `runs.rs:973-1006`.
Same 17 columns and mapping; only `SKIP LOCKED` differs. `pub(crate) struct LockedRunRow` + `into_locked`, read with `query_as!`. Keep both SQL literals byte-identical so `.sqlx/` stays valid; drop the now-unused `Ending` import in leases.rs.
Status: done (926d4dd): `LockedRunRow` read with `query_as!`, both literals unchanged. `Ending` stays imported in leases.rs (used throughout); the shared struct costs about what the copy did, so the gain is one mapping, not lines.

**S2. Status and delivery row mappings** — medium, small. `crates/hod-store/src/forges.rs:546-576`, `658-688`, `264-280`, `312-329`.
`StatusRow` with `query_as!` for `next_statuses`/`run_statuses`; one private `deliveries(org, id: Option<Uuid>, limit)` like `schedules()` (schedules.rs:231). Delivery SQL changes, so regenerate `.sqlx/` (on a private DB in a worktree).
Status: done, changed (4008f12): `StatusRow` and `DeliveryRow` with `query_as!`, and every SQL literal unchanged, so `.sqlx/` stays as it is. No merged `deliveries(id: Option<Uuid>)` query: once Postgres switches to a generic plan, `$2::uuid IS NULL OR d.id = $2` can no longer use the id as an index condition, and `get_delivery` is a point lookup on the webhook path.

**S3. Audit target filter uses `like_escape`** — low, trivial. `crates/hod-store/src/audit.rs:113-119`.
`format!("{}%", crate::runs::like_escape(p))`; byte-identical output.
Status: done (d9a2538).

**S4. One `notify_org` helper** — low, small. `crates/hod-store/src/forges.rs:692-701`.
Six copies of `SELECT pg_notify($1, $2)` (forges.rs:213, 692; schedules.rs:686; leases.rs:942; concurrency.rs:245; users.rs:47). Most send the org id, so `notify_org(executor, channel, org)`; `announce_access` keeps its own formatted payload.
Status: done (891740b): `notify_org(executor, channel, org)` in lib.rs; each caller keeps its executor and order. `announce_access` keeps its own payload.

**S5. `store_events` flush and read loops** — medium, small. `crates/hod-store/src/logs.rs:489-568`, `636-717`.
`take_chunk()` (the `len` is just `Building::end()` before the take) and `join_from(offset, rows)` for `read_log`/`read_service_log`. Skip the positional `Building::new(u64, u64, u64, ..)`: three `u64`s by position are easier to get wrong than the named literal.
Status: done (be813d7, review fix 97a1bee): `Building::take_chunk` (moves `len` to the end; the rows are built from the chunk's offset) and `join_from`, with unit tests for both. Checked with cargo-mutants on logs.rs before and after: the same 11 survivors by name, none new.

**S6. `parse_role<T>`** — low, trivial. `crates/hod-store/src/users.rs:129-137`, `invites.rs:63`, `tokens.rs:86`, `signin.rs:331`.
Next to `parse` in lib.rs; turbofish where inference needs it.
Status: done (bcdcb55): `parse_role<T: FromStr<Err = UnknownRole>>`, as `parse` needs `Err = String`.

**S7. `end_user_streams`** — low, trivial. `crates/hod-store/src/signin.rs:272-314`.
The disable and demote paths share the session/token UNION and NOTIFY loop. Move the SQL text unchanged so the `.sqlx/` entry still matches.
Status: done (130261f); the literal keeps its inner whitespace, so its `.sqlx` entry still matches.

**S8. User, JobToken and RegistrationToken row mappings** — low, small. `crates/hod-store/src/users.rs:147-217`, `runners/job_tokens.rs:83-89, 167-173`, `runners.rs:272-306`.
Private row structs with `From`/`TryFrom`; SQL unchanged.
Status: done for JobToken and RegistrationToken (7003785), whose mappings carry rules (the push grant, `configured`). User skipped: a plain field copy, no rule, no lines saved.

**S9. `rows.rs` small repeats** — low, small. `crates/hod-store/src/rows.rs:154, 219-223, 310-314, 416-420, 453, 539, 678-720`.
`kind_of(service)`, one `model_version()` (VERSION is 1, so the differing `-1`/`i32::MAX` fallbacks never run), `steps_for(kind, ..)`, and `FromStr`/`as_str` for `GroupKind`/`MarkLevel` in hod-api so `crate::parse` works. `status_enum!` is defined after `mod rows;` (hod-api lib.rs:9 vs 1033), so move the macro up or hand-write the impls.
Status: done (b8b9012): `kind_of`, `step_starts` takes the kind (all four sites), `MODEL_VERSION` checked at compile time in place of three fallbacks, and `GroupKind::as_str` plus `FromStr` for both enums hand-written in hod-api next to `as_str`, with a round-trip test (`status_enum!` would add `ALL`/`Display`). `MarkLevel` already had `as_str`.

**S10. Small std wins** — low, trivial. `crates/hod-store/src/runs.rs:677-683` (`filter.states.map(state_sets).unzip()`), `runners/leases.rs:847, 863` (compute `looping` once), `secrets.rs:217-218` and `tokens.rs:262` (needless clones), `forges.rs:158` and `cache.rs:98` (identity `secs` wrappers).
Status: done (4906eb4) but the tokens.rs:262 clone, skipped (no lines saved). The secrets insert keeps sending an empty array, not NULL (`as_deref().unwrap_or_default()`).

### hod-server

**V1. SSE plumbing shared by log_stream, rows_stream and events** — medium (verifier lowered from high), small. `crates/hod-server/src/log_stream.rs:80-257`, `rows_stream.rs:81-205`, `events.rs:264-325`.
Same `Stop` enum, `From` impl, `run()`, `emit`, attempt-result lookup, `Sse` + keep-alive construction and `KEEP_ALIVE`; each follower writes its `select!` twice to omit one branch. Put `Stop`, `finish`, `emit`, `sse`, `recv_live` (pending when the channel is gone) and `attempt_result` in `crate::stream_gate` or a new `sse` module; carry the comments over. A `None` channel never completes, which equals leaving the branch out.
Status: done, narrowed (cd2df5e): `src/sse.rs` holds `KEEP_ALIVE`, `sse()`, `Stop`, `outcome`, `emit`, `recv_live` (pending without a channel, so each log follower has one `select!`) and `end_event`. events.rs never had `Stop`, `run()` or an end event: it shares only `sse()` and `emit`. Each follower keeps its own `Lagged`/`Closed` handling and logging. New tests: keep-alive under paused time (fails without the keep-alive) and `recv_live`.

**V2. Log handlers: `log_bytes`, `last_event_id`, `sse_response`** — medium (verifier lowered from high), small. `crates/hod-server/src/api/logs.rs:57-351`, `rows.rs:202-226`, `events.rs:95-106`.
`get_log`/`get_service_log` differ only in `service`; the Last-Event-ID parse and the `x-accel-buffering: no` response are copied 3-4 times; `app.clone()` on a last use (logs.rs:170, 335, events.rs:94). events.rs adds `Cache-Control: no-store` on the returned response. Also move the stray `read_log` doc at logs.rs:87-90.
Status: done (3adee2d): `sse::last_event_id`, `sse::response` and `log_response`; `app` by value on last use. The events stream keeps its explicit `Cache-Control: no-store`: it isn't redundant, as axum's `Sse` sets `no-cache` and the /api middleware only fills a missing header. So the log and rows streams go out with `no-cache` (unchanged).

**V3. `forge_url` for Forgejo, GitLab and GitHub URLs** — medium, small. `crates/hod-server/src/config.rs:427-440`, `853-864`, `966-976`.
Same trim/parse/scheme/git-protocol checks; messages identical with the variable name as a parameter.
Status: done (32e7d92): `forge_url`; each forge still checks it where it did (GitHub after its secrets), with the same messages. New tests: the three messages, and GitHub's trailing slash.

**V4. `env_list` for comma lists** — medium (verifier: low-medium), small. `crates/hod-server/src/config.rs:650-659, 756-764, 792-800`, `config/auth.rs:107-115`.
`fn env_list<T: for<'a> From<&'a str>>(env, file) -> Vec<T>`; private is enough (config/auth.rs is a child module). Leave `HOD_GIT_PROTOCOLS` (keeps empty parts).
Status: done (0599b5e): `comma_list`; `HOD_GIT_PROTOCOLS` left out (it keeps empty parts so they are refused).

**V5. `stream_end` reuses `ended()` and a new `revoked()`** — medium, trivial. `crates/hod-server/src/auth/caller.rs:331-350`.
`match (self.session, self.token)`; rename the local `ended` at line 326 (it shadows `fn ended()`, so the draft didn't compile).
Status: done (dfcb19f), with a `revoked()` for the two copies of the token message.

**V6. `session_cookie` / `login_cookie`** — medium, small. `crates/hod-server/src/auth/admin.rs:103-122`.
The cookie name always comes with the same SameSite (Strict / Lax) at five call sites; make `set_cookie` private. `onward()` still needs `session_name` for the fixation lookup (login.rs:457-458).
Status: done (9a2ea7d): `session_cookie` (Strict) and `login_cookie` (Lax); `set_cookie` is private, and `onward` no longer takes the name. The sign-in tests now assert both SameSites (only Strict was asserted before).

**V7. `components()` prefix walk and nested-component queueing** — medium, small. `crates/hod-server/src/git/fetch.rs:479-588`.
`prefixes(path)` iterator and `queue_refs(..)`; the inputs are normalised paths (`group_path`, `link_target`). Needs `use hod_pipeline::Files as _;` in the helper.
Status: done (0bb3884): `prefixes` for both walks (their bodies differ and stay) and `queue_refs` for both queueing copies, which enforce one component cap. It costs 18 lines, mostly the helper's signature and doc.

**V8. `fetch_blocking` uses `read_blob`** — medium, trivial. `crates/hod-server/src/git/fetch.rs:379-393`.
Move the stray doc at 596 to `fetch_blobs`. Optional `what` parameter for `fetch_blobs`, which also fixes `hod.lock` fetch failures being reported as "fetching components".
Status: done (7a41694): the pipeline file goes through `fetch_blobs` and `read_blob`; `fetch_blobs` names what it fetches, so a failed `hod.lock` fetch says `hod.lock`, not "components".

**V9. Decoding a job's pipeline** — medium, small. `crates/hod-server/src/runners.rs:232-272, 1030-1044`, `runners/identity.rs:102-162`.
`stored_pipeline(data)` and `job_def(pipeline, name) -> Result<&ir::Job, String>` as separate helpers, so `assignment` and `mint` keep their current check order (a combined helper would move the job lookup ahead of `set_steps`/`job_access`). Optional `need_results`.
Status: done (e9fbb0a): `stored_pipeline`, `stored_event` and `job_def` in runners/messages.rs, called in place, so `assignment` keeps its order and its "vanished after dispatch". Found, not changed: `assignment` evaluates step `if:`s with the outputs filtered to `outputs_read(def)`, `mint` with all stored outputs.

**V10. `may_run` and one `from_fork`** — medium, trivial. `crates/hod-server/src/runners/secrets.rs:155-171, 56-61`, `identity.rs:47-53, 86-91` (finding cited secrets.rs:265/374; corrected).
Secret and identity grants use the same "step may run" test; make `identity::from_fork` `pub(super)` instead of the inline copy.
Status: done (3a30ca7): `identity::may_run` and `identity::from_fork`, used by the secret grants too.

**V11. `check_upstream` builds `Upstream` once; `internal` = `Refused::internal`** — medium, trivial. `crates/hod-server/src/git/proxy.rs:222-257, 320-327`.
Status: done (659e448): one `Upstream`, with the anonymous read still exempt from the prefix check; two callers (not one) use `Refused::internal`.

**V12. `trigger::fetch` for start and check_schedule** — medium, small. `crates/hod-server/src/trigger.rs:190-221, 343-368`.
Takes `Option<(&Arc<dyn Forge>, &RepoRef)>` (what `for_url` returns), called with `on_forge.as_ref().map(|(f, r)| (*f, r))`. The egress-guard decision then lives in one place.
Status: done (21fd29f): `fetcher` holds the credential lookup and the egress decision; each caller keeps its own error handling. A new test checks that a schedule check of a private address is refused, as a trigger is.

**V13. `Blobs::checked` and `found`** — medium (verifier: low), small. `crates/hod-server/src/blobs.rs:200-301`.
Seven methods repeat the key check, three the NotFound → None match. Leave `delete`, `list` and `total_size` NotFound handling alone.
Status: done (0701687): 9 key checks (not 7) and 3 NotFound matches; `checked` returns `()`.

**V14. `stop_change`** — medium (verifier: low), trivial. `crates/hod-server/src/advance.rs:713-723, 795-805`.
Status: done (a2a811a).

**V15. `find_job`** — medium (verifier: low), small. `crates/hod-server/src/api/runs.rs:701-718`, `api/logs.rs:107-111`.
Also replace the `[job_to_api(job)]` array trick with `std::slice::from_mut`.
Status: done (d908f0d): `find_job` returns the run too; about 6 lines more, for one 404 text.

**V16. `list_projects`: one history check, reuse `project_to_api`** — medium, small. `crates/hod-server/src/api/runs.rs:477-519`.
Status: done (22b76e8).

**V17. `page_limit`** — medium, trivial. `crates/hod-server/src/api/runs.rs:774-782`, `members.rs:752-760`, `search.rs:64-68`.
Cursor via `.filter(..).map(Uuid::parse_str).transpose()`; members.rs starts from `q.cursor.as_deref()`. Leave schedules/webhooks (they clamp 0 to 1).
Status: done (b5e1f81): `page_limit` and `parse_cursor` in `api.rs`; search keeps its own limits. The audit list's bad cursor now says "invalid cursor", as runs does, with a test.

**V18. Rerun audit value from `RerunJobs`, not Debug** — medium, trivial. `crates/hod-server/src/api/runs.rs:653-663`.
`json!({"attempt": attempt, "jobs": req.jobs})` serializes to the same "failed"/"all"; keep the log field name `which`.
Status: done (d84ac28), with a test of the rerun's audit value.

**V19. `server_error` closure for login** — low (verifier lowered), small. `crates/hod-server/src/auth/login.rs:164-477`.
Only the eight one-to-one sites (164, 270, 333, 341, 417, 430, 461, 474).
Status: done (c133825): `server_error(what)`, generic over `Display`, for the 8 sites; the two that differ stay.

**V20. Testing: `shared_container`** — medium, small. `crates/hod-server/src/testing.rs:1187-1220`, `testing/garage.rs:69-160`, `testing/vault.rs:136-191`.
Returns Running/Stopped/Missing; callers keep their own start/create. `docker` takes `&[String]` today.
Status: done (4eb7aaa): `shared_container` returns `Container::{Running, Stopped, Missing}`; GitLab only checks that its container runs, so it stays. Checked by stopping each container, and then by removing Garage and Vault, before running their tests.

**V21. Testing: generic `docker()`** — low (verifier lowered), small. `crates/hod-server/src/testing.rs:1239-1249`.
`fn docker<I, S: AsRef<OsStr>>(args: I)`; drops the `Vec<String>` copies. Every call site must change together (`.into()` no longer infers).
Status: done (838b2fd); `forgejo_container` still builds its `Vec<String>`.

**V22. Testing: `app_like` for `another`/`restart`** — medium, trivial. `crates/hod-server/src/testing.rs:331-387`.
Both also silently drop `limits`, `stream_caps` and `sign_in` that `start_opts` sets; fixing that is a separate behaviour change.
Status: done (9a508de); `limits`, `stream_caps` and `sign_in` are still dropped, as before.

**V23. Tests: `create_run` / `GitRepo::head`** — low (verifier lowered), small. `crates/hod-server/tests/it/runners.rs:290-303` and six other sites in `tests/it/`.
Leave sign_in.rs:623 (cookie auth).
Status: done (7edbaf5): `TestServer::create_run` for 6 sites. `GitRepo::head` skipped (0 lines saved).

**V24. `rows::stream` is not async** — low, trivial. `crates/hod-server/src/api/rows.rs:202`; `.await`s at 316, 422.
Status: skipped (no lines saved, no trap).

**V25. `tokens::new` error mapping and `NOT_MEMBER`** — low, trivial. `crates/hod-server/src/api/tokens.rs:141-161`, plus sessions.rs, invites.rs, runners.rs.
`new_secret(kind)` in api.rs (6 copies), `not_member` for the two store calls and `check_asked` (line 95).
Status: done (3f28352): `new_secret` for the 6 API copies and `not_member` for the 3 copies of the message. It saves 2 lines; kept because the copies of one message could drift apart.

**V26. `identities_of`** — low, trivial. `crates/hod-server/src/api/members.rs:208-213`, `sessions.rs:205-210`.
Leave the `find_user(&user.id.to_string())` re-read: inlining it is longer and copies the 404 text.
Status: skipped (the helper added 3 lines; a low with no trap).

**V27. Misplaced doc and flatter let-else in `read_log`** — low, trivial. `crates/hod-server/src/api/logs.rs:87-90, 380-389`.
Status: done (c06763c).

**V28. `slowest_jobs` argmax with `max_by_key`; `transpose`** — low, trivial. `crates/hod-server/src/api/runs.rs:183-189, 225-238, 463-469`.
`max_by_key(|&(name, mean)| (mean, Reverse(name)))` picks the same entry (BTreeMap order, earlier name on ties).
Status: done in part (29d0918): `max_by_key` only. The two `transpose` sites came out longer after rustfmt, so they stay.

**V29. `oidc_who`: dead `email_verified` filter** — low, trivial. `crates/hod-server/src/auth/login.rs:509`.
Lines 498-500 already remove unverified emails. Reading `auth_time` once (154-159, 394-398) is optional; keep a test that a non-integer value fails reauth.
Status: done (2b2a690). Reading `auth_time` once skipped (optional, no lines saved).

**V30. `kek_counts` and old-key check** — low, trivial. `crates/hod-server/src/secrets/rotate.rs:105-179`.
Sum the chained counts; in `check_keys` compare IDs instead of searching warning text.
Status: done (d07066a): the two count lists are summed, and `check_keys` finds an unused old key by ID; the warning-text search could match one ID inside another.

**V31. JWKS lookup without the two-pass loop** — low, small. `crates/hod-server/src/auth/oidc.rs:337-360`.
Try the cache, else fetch once with `Option::insert`. Removes an `expect` and a redundant second GET on a cold cache with an unknown kid. Use a `pick` fn rather than a closure returning a borrow.
Status: done (45674e6): the cache, else one fetch through `Option::insert`, and a `pick` fn; the `expect` is gone. New test `an_unknown_key_fetches_the_jwks_once`, which fails on the old code (2 fetches).

**V32. `private()` headers and `headers::CSP`** — low, trivial. `crates/hod-server/src/auth/login.rs:193-206, 525-557`.
Call `private(&mut r)` before taking `r.headers_mut()`.
Status: done (eee9d88): `private()` for `see_other` and `onward`; `onward` keeps its explicit CSP, now `headers::CSP`.

**V33. `CryptoError` derives `thiserror::Error`** — low, trivial. `crates/hod-server/src/secrets.rs:48-78`.
Status: done (2c1de26).

**V34. Config size, rate and stream blocks** — low, small. `crates/hod-server/src/config.rs:460-617`.
A `size` closure and a `set_number<T: FromStr>`; rename its `env` parameter. Leave `log_limit`.
Status: skipped: written, it added 11 lines (the `size` calls and `set_number` cost more than the copies). `log_limit`'s `n > 0` filter is redundant (`parse_size` refuses 0) but harmless.

**V35. `forges.rs`: merge two arms, inline `wait`** — low, trivial. `crates/hod-server/src/forges.rs:75-77, 204-213`.
Status: done (78d0092).

**V36. `lease_watcher` ms round trip** — low, trivial. `crates/hod-server/src/runners/lease_watcher.rs:105-111` (finding cited 307; corrected). Drop the `Duration` import.
Status: done (ab817e1).

**V37. `plan_slots` with `slots.last()`** — low, trivial. `crates/hod-server/src/schedules.rs:239-254`.
Status: done (29e7167).

**V38. `logs.rs`: one key builder; list services once** — low, trivial. `crates/hod-server/src/logs.rs:54-78, 154, 163`.
Status: done (90841c6).

**V39. `styles_for` in rows_stream** — low, trivial. `crates/hod-server/src/rows_stream.rs:144-168`. Pass `&[&*rows]`; import `BTreeMap`, `LogStyle`.
Status: done (0eb7b26).

**V40. One poison-tolerant `lock`** — low, trivial. Copies at `crates/hod-server/src/events.rs:218`, `logs.rs:80`, `stream_gate.rs:155`, plus 14 inline sites in limits*, runners.rs, forges.rs.
Status: done (60812df): 3 helpers and 13 inline sites (not 14) go through `crate::lock`.

**V41. `complete_job` alias and `plan_changes` double search** — low, trivial. `crates/hod-server/src/advance.rs:410-424, 645-646`.
Status: skipped (2 lines, no trap).

**V42. `lock_mismatch` parses once; `any_of`; `artifact_key`** — low, trivial. `crates/hod-server/src/components.rs:494-496, 559-563, 593-622, 653-657, 799-803`.
Status: done (fe89ed1).

**V43. Tests: `put_new` for secrets** — low, small. `crates/hod-server/tests/it/secret_release.rs:48-73`, `secrets.rs:70-95, 256-279`.
Status: done (006ae80).

**V44. `TestForge` cleanup** — low, trivial. `crates/hod-server/src/testing.rs:630-718`.
Delete unused `root()`, make `posted`/`ids` private (keep `unreachable`, `failures`, `delays` public), one `build(github)` constructor instead of `Arc::into_inner`.
Status: done (473ee67): about 2 lines, kept for the unused `root()` and the public fields that shadowed their own accessors.

**V45. Tests: `Runner::take` and `client_at`** — low, trivial. `crates/hod-server/tests/it/runners.rs:44-50, 119-179`.
`take`'s doc says "until it gets a job" but syncs once.
Status: done in part (d4eb6cb): `take` through `try_take`, with its doc fixed. `client_at` skipped (it added lines).

**V46. `test_certificates` returns `paths`; `short_id`** — low, trivial. `crates/hod-server/src/testing.rs:596-620`; short-ID copies at testing.rs:928, `testing/vault.rs:45-48` (finding cited 205; corrected), `testing/gitlab.rs:77-82`.
Status: done (fa7888f): about 1 line, kept so the UUIDv7 reason lives in one place.

### hod-runner

**R1. `fail_setup` for the two setup failures** — medium, small. `crates/hod-runner/src/assignment.rs:170-237`.
Status: done (9d600dc).

**R2. `StorageCtx::handle` builds one reply** — medium, small. `crates/hod-runner/src/assignment.rs:605-688`.
Each arm returns `Result<storage_reply::Result, StorageError>`; the `put` flag and `unreachable!("answered above")` go away.
Status: done (6d7c2be); the `put` list, which a new put request could have been left out of, goes.

**R3. `during()` for the watch-leases-and-signals loop** — medium, medium. `crates/hod-runner/src/supervisor.rs:645-809`.
Three copies of safety-relevant lease fencing (`renew` 656-666, `call` 705-715, `wait` 794-808). Use a free function over the five `&mut` fields first; a `Watch` sub-struct touches every other `self.jobs`/`self.stops`.
Status: done (9403cbe). Tests check that a job whose lease ran out is stopped during a wait (failing without `fence`) and that a second stop gives up; the runner e2e tests pass as before.

**R4. Control arm only records the request** — low, trivial. `crates/hod-runner/src/assignment.rs:447-465`.
The check after the select already sends SIGTERM and arms `kill_at`; reword its comment at 461.
Status: skipped (2 lines in signal handling; full equivalence needs the `kill_at.is_none()` gate kept).

**R5. Merge the two `Err` arms** — low, trivial. `crates/hod-runner/src/assignment.rs:239-262`.
Status: done (c15f7a1).

**R6. `Pipe::request(impl Into<Request>)`** — low, trivial. `crates/hod-runner/src/pipe.rs:146` (finding cited 592; corrected), seven call sites in `job_process.rs`.
The test at pipe.rs:268-274 must drop its `.into()` (E0283 otherwise). Skip the `found_dir` helper.
Status: done (23b3c8a).

**R7. `job_process` uses `assignment::grace`** — low, trivial. `crates/hod-runner/src/job_process.rs:90-95`.
The job process must kill host steps before the supervisor's SIGKILL, so the "at least 1 s" rule should live once.
Status: done (a96cc62).

**R8. One `now_ms`** — low, trivial. `crates/hod-runner/src/assignment.rs:1040-1044`, `job_process.rs:572-576`.
Put it in main.rs; trim the job_process.rs:18 import.
Status: done (0a7aed7).

**R9. `lifetime()` with `SystemTime`** — low, trivial. `crates/hod-runner/src/supervisor.rs:243-249`.
Use `UNIX_EPOCH.checked_add(..)`: plain `+` would panic on Windows for a huge server-sent expiry.
Status: dropped: `lifetime()` does saturating integer arithmetic, with no `SystemTime +`, and can't panic (listed in section 4).

**R10. Reuse the stored TLS config** — low, trivial. `crates/hod-runner/src/supervisor.rs:521`.
`hod_tls::http(TLS.get().cloned())?`, as `client()` already does at 191.
Status: done (e808aed).

**R11. Move log bytes instead of cloning** — low, trivial. `crates/hod-runner/src/job_process.rs:432-467`.
Status: skipped (no lines saved; one allocation per log line).

### hod-runner-proto

**RP1. Compare the JWT header with `json!`** — low, trivial. `crates/hod-runner-proto/src/identity.rs:187-190`.
Keep `HEADER` for `sign`; add a test that it parses to the same value.
Status: skipped (no lines saved, no trap).

### hod-forge

**F1. Shared `header`, `truncate`, `http_client`, `checked_delivery_id`, `API_VERSION`** — medium, small. `crates/hod-forge/src/forgejo.rs:45-67, 111, 291-298` and the same in gitlab.rs, github.rs, github_signin.rs.
Name the delivery-id helper `checked_delivery_id` so it doesn't read like the `Forge::delivery_id` method. Move the `truncates_on_characters` test to lib.rs.
Status: done (bfacf5f).

**F2. `retryable` and `http_failure` for status errors** — medium, small. `crates/hod-forge/src/forgejo.rs:208-224`, `gitlab.rs:318-341`, `github.rs:352-367`.
Keep each forge's message layout (Forgejo/GitLab: "{code} {reason} for {repo}@{sha}: {text}"; GitHub: "{doing}: ..."), so one shared format string won't do. Write the short SHA as `sha.get(..12).unwrap_or(sha)`.
Status: done (7454414); a temporary test matched the old rules for codes 100-599. GitLab keeps its 409 on top.

**F3. `push_hook` for the three `convert_push`** — medium, medium. `crates/hod-forge/src/forgejo.rs:395-452`, `gitlab.rs:518-575`, `github.rs:745-803`.
Same tag/branch/diff-base logic, which decides diff bases for `changed()`. Forgejo and GitLab pass `created/deleted: false`. Remove `let _ = p.project.id;` (gitlab.rs:564) and keep the field with `#[allow(dead_code)]` so serde still requires it.
Status: dropped: the forges mark created and deleted pushes differently, and this decides diff bases for `changed()` (2026-12-05).

**F4. `segment_ok` and `repo_path`** — low, trivial. `crates/hod-forge/src/lib.rs:277-307`.
Delete gitlab's `repo_ref` wrapper (gitlab.rs:398-402). Only forgejo has a `repos_on_this_forge` test; add GitLab and GitHub cases.
Status: done (a749f2c), with a GitHub `repos_on_this_forge` test.

**F5. `hmac_sha256` helper** — low, small. `crates/hod-forge/src/forgejo.rs:71-105`, `github.rs:380-384, 487-490`, `gitlab.rs:135-143`.
`ct_eq` resolves to the slice impl, so the compare stays constant-time.
Status: done (6f55302), checking through `Mac::verify_slice`.

### hod (CLI)

**K1. One request helper for the HTTP verbs** — low (verifier lowered), small. `crates/hod/src/api.rs:287-323`.
`req(&self, client, Method, path)`; add `use reqwest::Method`.
Status: done (5b51efd): `req(Method, path)`; the named verbs stay as one-line wrappers, so callers didn't change.

**K2. `server_url()` instead of three copies** — low, trivial. `crates/hod/src/api.rs:337, 358, 370`.
Status: done (ae04ecb): named `server()`.

**K3. Use `context::short_ref`** — medium, trivial. `crates/hod/src/deliveries.rs:60-64`, `runs.rs:263-267`, `main.rs:457-461` (two findings merged).
Status: done (624494e).

**K4. `short_sha` with `str::get`** — medium, small. `crates/hod/src/runs.rs:277, 288`, `view.rs:330`, `deliveries.rs:78`, `context.rs:211`.
Byte slicing panics on non-ASCII server data. Leave the other crates' copies.
Status: done (1e95906): `context::short_sha` (`str::get`), with a test of a string cut inside a character.

**K5. `get_job` and fetch failed jobs once** — medium (verifier: low), small. `crates/hod/src/view.rs:229-299`.
The helper is safe as a pure extraction. A cache in `view()` must cover failed jobs plus the first `MAX_GUARD_JOBS` with a result, and `watch()` keeps calling `failures()` without it.
Status: done (6bb49fd): the `get_job` extraction only, with no cache.

**K6. `job_mark`** — low, trivial. `crates/hod/src/console.rs:161-166, 332-337`.
Status: done (def0139).

**K7. `check` uses `scalar()`** — low, trivial. `crates/hod/src/component.rs:322-334`.
Status: done (665afff).

**K8. `review()` string-list table** — medium, small. `crates/hod/src/components.rs:825-878`.
Use `Yaml::as_str` and a type alias for the fn pointer.
Status: done (0b43c2f): a table of (message, section, key, name reader) with `Yaml::as_str`.

**K9. `update_one` cleanup** — low, trivial. `crates/hod/src/components.rs:458-527`.
Drop the bare block, take `&str`, look up `old.components` once, use the imported `Prefixes`.
Status: done (a7e9d89).

**K10. One `needs_docker` block** — low, trivial. `crates/hod/src/local.rs:135-149`.
Status: done (4461970).

**K11. `save_personal`** — low, small. `crates/hod/src/login.rs:127-176`.
Takes `&PersonalToken`; write `std::path::PathBuf`.
Status: done (93ac765).

**K12. `run_exit`** — low, trivial. `crates/hod/src/view.rs:165-169`, `logs.rs:166-170`. Remove `RunResult` from the logs.rs import.
Status: done (a176949): `run_exit` in `output.rs`, next to `run_state`.

**K13. `job_why`** — low, trivial. `crates/hod/src/runs.rs:306-309`, `view.rs:357-360`.
Status: done (86df98f): `job_why` in `output.rs`, next to `job_state`.

**K14. Dead `else if !live { continue; }`** — low, trivial. `crates/hod/src/view.rs:144-150`.
Status: done (76e8c57).

**K15. `ensure` returns `PathBuf`** — low, trivial. `crates/hod/src/runner/install.rs:26-29`.
Status: done (e4e1404): `Found` is gone.

**K16. Hoist `Api::new` + `org()` in `runner_tokens`** — low, trivial. `crates/hod/src/runner_tokens.rs:84-127`.
Status: done (0b581b3).

**K17. `anyhow!` instead of `format!` + `Error::msg`** — low, trivial. `crates/hod/src/main.rs:355-364`, `runs.rs:96-98`, `logs.rs:106-109`, `local/secrets.rs:139-179`, `api.rs:223-239, 369-380`.
In `execute`, keep the message-building closure and end it with `anyhow::Error::msg(msg)`.
Status: done (62fdf83).

**K18. Fold `find_pipeline` and `find_default`** — low, trivial. `crates/hod/src/main.rs:384-397`.
Status: done (92913d4): `find_default` folded into `find_pipeline`.

### hod-auth

**A1. `named_enum!` for Role, ProjectRole, TokenRole** — medium, small. `crates/hod-auth/src/lib.rs:79-252`.
Today a new variant compiles even if `ALL` misses it, and `FromStr` then can't parse it. Define the macro before line 79 (macro_rules is textually scoped); keep `impl TokenRole { org_cap, .. }` separate.
Status: done (df90de1), without a macro: a test checks each `ALL` against strum's `VariantArray`, derived under test only.

### hod-egress-guard

**G1. `interface_in` with `ipnet::Ipv4Net` (latent bug)** — medium (verifier: low), small. `crates/hod-egress-guard/src/main.rs:232-257`.
A prefix over 32 underflows `32 - bits` (panic in debug, mask 0 and a wrong interface in release). Add `ipnet.workspace = true` and parse the subnet with ipnet, but keep the address-column parsing as is: point-to-point lines print a bare address (`inet 10.0.0.1 peer ...`).
Status: done (eda5769).

**G2. One exit path in `main`** — low, trivial. `crates/hod-egress-guard/src/main.rs:99-128`.
Keep the "Hod waits for `ready`" comment on the `run()` path only.
Status: done (b821fb9).

**G3. `sni()` prefix checks inside the closure** — low, trivial. `crates/hod-egress-guard/src/peek.rs:31-68`.
Or a named `server_name(hs)` helper. Add a test for a non-ClientHello handshake; the moved branches aren't covered today.
Status: done (a65333e).

**G4. Needless clones** — low, trivial. `crates/hod-egress-guard/src/proxy.rs:53`, `dns.rs:89`.
Status: skipped (no lines saved, no trap).

### hod-egress

**E-1. One `v4(hi, lo)` helper** — low, trivial. `crates/hod-egress/src/lib.rs:91-126`.
`!((hi<<16)|lo) == (!hi<<16)|!lo`, so the Teredo client address is unchanged.

### hod-tls

**T1. `Error::ca` and private `read_certs`** — low, trivial. `crates/hod-tls/src/lib.rs:86-120`.
Status: skipped (an `Error::ca` helper costs the lines it saves).

### celcheck (Go)

**Go1. `slices.Contains` and a named `boundedAsOutput`** — low, trivial. `celcheck/main.go:243-247, 310`.
Line 310 relies on `&&` binding tighter than `||`; name it. Add `"slices"` to the imports.

## 4. Considered and rejected

Do not re-propose these without new evidence.

- `crates/hod-server/src/limits/rate.rs:255` (Gcra fields to an array): the exhaustive `gcra()` match ties each limit to its limiter; an array ties them by position only, so a reordered enum would silently apply the wrong rate limit.
- `crates/hod-server/src/runners.rs:470` (`Refusal::new` for "22 literals"): there are 9 call sites, most wrapping long `format!`s; a positional constructor is cosmetic and the cited sites were wrong.
- `crates/hod-server/src/logs.rs:288` (shared advisory-locked sweep loop): saves ~10 lines for a generic async helper with two users; lease_watcher has a different shape.
- `crates/hod-server/tests/it/webhooks.rs:123` (one polling helper for ~15 loops): many loops print their last value on failure, some are sync or busy loops; the helper would be as long and less clear.
- `crates/hod-server/tests/it/cache.rs:60` (shared `trigger::Source` builder): five other literals exist and the compiler flags each; ~12 lines saved in tests.
- `crates/hod-server/src/testing.rs:822` (`deliver_as` for GitHub/Forgejo delivery): a 7-parameter helper with positional header names is harder to read than two 20-line functions.
- `crates/hod-engine/src/matrix.rs:350` (stop/interrupt and map-removal helpers): cited lines don't exist; three helpers to remove two small duplicates, about line-neutral.
- `crates/hod-engine/src/job.rs:587` (closure for private dirs, `in_docker` field): the closure is taste; the field is redundant state that can drift from `executor`.
- `crates/hod/src/local/identity.rs:64` (shared `by_name` for `--identity`/`--secret`): needs lifetime-generic plumbing and an owned/borrowed conversion to save ~4 lines; the empty checks differ.
- `crates/hod-executor/src/docker.rs:869` (shared `rm` exec builder): no lines saved and the empty-list guard gets less clear.
- `crates/hod-auth/src/token.rs:62` (derive `Kind::name` from `prefix`): strings still appear in `PATTERN`, a test already ties all three, and byte slicing is less clear.
- `crates/hod-api/src/lib.rs:1387` (`path_segment` without `format!` per byte): not simpler, negligible speed, and against the codebase's common idiom.
- `crates/hod-tls/src/lib.rs:135` (shared builder for `http`/`blocking_http`): saves ~2 lines once the required `let` for the clippy allow is kept; the sketch didn't compile.
- R9, `crates/hod-runner/src/supervisor.rs` `lifetime()` (`UNIX_EPOCH.checked_add`): it already does saturating u128 arithmetic with no `SystemTime +`, so it can't panic; the crate is Unix-only, so the Windows case doesn't arise (2026-12-05).
- F3, `crates/hod-forge/src/{forgejo,gitlab,github}.rs` `convert_push` (one `push_hook`): the forges mark created and deleted pushes differently (GitLab only by an all-zeros `before`), and this code decides diff bases for `changed()`; the copies stay (2026-12-05).
- `crates/hod-egress/src/lib.rs:332` (`note()` lock helper): two lock sites in one 20-line impl; the inline form matches the rest of the workspace.

## 5. Method

- **Scope.** All Rust crates under `crates/` plus `celcheck/` (Go). Excluded: generated code in `crates/hod-proto/src/gen`, `crates/hod-runner-proto/src/gen` and `crates/hod-runner-proto/src/connect` (verified to contain no `unsafe`), `target/`, `mutants.out*`. The UI TypeScript (`ui/`) was not covered.
- **Unsafe.** A grep for `\bunsafe\b` found the sites (one hit, ui.rs:43, is the CSP string `'unsafe-inline'`). One auditor per file with unsafe read each site, its callers and the relevant dependency source (libc 0.2.191, vte 0.15.0, wasmtime 50.0.3, rustix 1.1.6, nix 0.31.4, socket2 0.6.5 from Cargo.lock). Every unsafe finding then went to a soundness verifier, which re-read the tree and could confirm, correct or refute it.
- **Simplifications.** The code was cut into 16 slices (hod-server split into several; store; pipeline; engine; CLI; executor; runner; forge/oci; log/cel; small crates). Each finding then went to two skeptic verifiers: a behaviour lens (does it compile and preserve behaviour, including error text, ordering, wire formats and `.sqlx/` caches) and a value lens (is it actually simpler, and worth doing). A finding was kept only if neither lens refuted it; the verifiers' corrected proposals, line numbers and severities are used above.
- **No builds.** Read-only: Read, grep and `git log` only; no `cargo build`, `test` or `clippy` (builds are memory-capped and shared). "Compiles" claims are by reading, so expect small fixes (imports, visibility) when applying.
