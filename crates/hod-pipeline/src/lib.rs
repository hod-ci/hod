//! Compiles `.hod/pipeline.yaml` into the pipeline IR (`hod.v1.Pipeline`),
//! type-checks its CEL expressions, evaluates them against events, and plans
//! what a run would do.
//!
//! ```no_run
//! let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET)?;
//! let src = std::fs::read_to_string(".hod/pipeline.yaml")?;
//! match hod_pipeline::compile(".hod/pipeline.yaml", &src, &mut checker) {
//!     Ok(p) => println!("{} jobs", p.ir.jobs.len()),
//!     Err(diags) => eprintln!("{diags}"),
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

#[cfg(feature = "compile")]
mod compile;
pub mod concurrency;
mod decide;
mod diag;
mod eval;
pub mod event;
pub mod failure;
pub mod files;
#[cfg(feature = "compile")]
pub mod lock;
pub mod outputs;
pub mod plan;
pub mod presets;
pub mod push;
#[cfg(feature = "compile")]
mod yaml;

#[cfg(feature = "compile")]
pub use compile::keys;

/// The JSON Schema (draft-07) for `.hod/pipeline.yaml`, for editors: it
/// checks shapes, and the compiler checks the rest. Written by hand and
/// tested against `keys` (`tests/it/schema.rs`); `hod schema pipeline`
/// prints it, and the docs site serves it.
pub const PIPELINE_SCHEMA: &str = include_str!("../schema/pipeline.json");

/// The JSON Schema for job group files under `.hod/jobs/`
/// (design/job-groups.md): one key, `jobs:`, each a job as in
/// [`PIPELINE_SCHEMA`], whose definitions it shares (`tests/it/schema.rs`
/// checks they match). `hod schema jobs` prints it.
pub const JOBS_SCHEMA: &str = include_str!("../schema/jobs.json");
#[cfg(feature = "compile")]
pub use compile::{
    GroupPathError, MAX_GROUP_FILE_BYTES, MAX_GROUP_FILES, MAX_JOBS, MAX_MATRIX_JOBS, MAX_RETRIES,
    component_refs, export_problem, group_path, group_refs, is_service_name, parse_duration,
    published_refs, published_refs_with,
};
pub use decide::{Decision, Skip, decide_job};
pub use diag::{Diagnostic, Diagnostics, Pos};
pub use eval::{Context, EvalError, Pipeline, StepEval, StepState, Tri, VarValues};
pub use files::{FileKind, Files, FsFiles, MapFiles, NoFiles, Published};
pub use hod_proto::hod::v1 as ir;

/// The environment variables Hod sets in every job. A pipeline's `env:`
/// can't set them (nor [`STEP_ENV`]; other `HOD_*` names are free, such as
/// the CLI's `HOD_SERVER`), and they are left out of step cache keys.
pub const BUILTIN_ENV: &[&str] = &[
    "HOD",
    "HOD_RUN_ID",
    "HOD_RUN_ATTEMPT",
    "HOD_JOB",
    "HOD_EVENT",
    "HOD_REF",
    "HOD_SHA",
    "HOD_BRANCH",
    "HOD_TAG",
    "HOD_SCHEDULE",
    "HOD_BASE_BRANCH",
    "HOD_WORKSPACE",
    "HOD_OUTPUTS",
    "HOD_SECRETS",
    "HOD_IDENTITY_TOKEN_FILE",
];

/// The variables Hod sets for some steps only: a component step's
/// directories (its inputs as `HOD_INPUT_<NAME>` are the user's values,
/// not these) and a post's `HOD_JOB_STATUS`. Reserved like
/// [`BUILTIN_ENV`]: they are paths or per-run values, left out of step
/// cache keys.
pub const STEP_ENV: &[&str] = &[
    "HOD_COMPONENT_DIR",
    "HOD_INPUTS",
    "HOD_EXPORTS",
    "HOD_EXPORT_FILES",
    "HOD_JOB_STATUS",
];

/// Whether Hod sets the variable `name` itself ([`BUILTIN_ENV`],
/// [`STEP_ENV`]), so `env:` can't. Every other name is the user's, `HOD_*`
/// ones included.
pub fn hod_sets(name: &str) -> bool {
    BUILTIN_ENV.contains(&name) || STEP_ENV.contains(&name)
}

/// The job key a compiled job belongs to: the name under `jobs:`, which
/// `needs` and `jobs.<name>` use. A matrix instance's name adds its values.
pub fn job_key(job: &ir::Job) -> &str {
    job.matrix.as_option().map_or(&job.name, |m| &m.job)
}

/// The `runs-on` labels that put a job without an image on the host, on a
/// machine of that OS (execution.md, section 3).
pub const HOST_OS_LABELS: [&str; 2] = ["macos", "windows"];

/// The host a component talks to, from the value of an input its
/// `needs.network` names (`inputs.<name>`): a URL's host
/// (`https://npm.acme.internal:8443/x` is `npm.acme.internal`), or a bare
/// host name. Lowercased; `None` for a pattern (`*`), an empty host or
/// anything else that isn't a host name.
pub fn input_host(value: &str) -> Option<String> {
    let v = value.trim();
    let rest = v.split_once("://").map_or(v, |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match hostport.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|b| b.is_ascii_digit()) => h,
        _ => hostport,
    }
    .trim_end_matches('.')
    .to_ascii_lowercase();
    let ok = !host.is_empty()
        && !host.starts_with(['.', '-'])
        && !host.contains("..")
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    ok.then_some(host)
}

/// Whether `job` may run on the host executor rather than in a container:
/// its `runs-on` names macOS or Windows and it has no image, or one that
/// may evaluate to nothing. Host jobs share the runner's OS user, so the
/// server runs one that has secrets alone on its runner (secrets.md,
/// phase S5).
pub fn may_run_on_host(job: &ir::Job) -> bool {
    use ir::__buffa::oneof::template_part::Part;
    let literal_image = job.image.as_option().is_some_and(|t| {
        t.parts
            .iter()
            .all(|p| matches!(p.part, Some(Part::Literal(_))))
            && t.parts
                .iter()
                .any(|p| matches!(&p.part, Some(Part::Literal(l)) if !l.is_empty()))
    });
    !literal_image
        && job
            .runs_on
            .iter()
            .any(|l| HOST_OS_LABELS.contains(&l.as_str()))
}

/// The steps of `job` whose component has a `post:`, in the order their
/// posts run: the last step's first. Posts come after the job's steps,
/// numbered on from them (design/components.md, section 6).
pub fn post_steps(job: &ir::Job) -> Vec<usize> {
    (0..job.steps.len())
        .rev()
        .filter(|&i| {
            job.steps[i]
                .component
                .as_option()
                .is_some_and(|c| c.post.is_set())
        })
        .collect()
}

/// The display names of `job`'s steps, its posts included: a step's
/// `name`, or the first line of its script, and `post: <name>`.
pub fn step_names(job: &ir::Job) -> Vec<String> {
    let name = |s: &ir::Step| {
        if !s.name.is_empty() {
            return s.name.clone();
        }
        let line = s.run.lines().next().unwrap_or_default().trim();
        line.chars().take(80).collect()
    };
    let mut out: Vec<String> = job.steps.iter().map(name).collect();
    out.extend(
        post_steps(job)
            .into_iter()
            .map(|i| format!("post: {}", name(&job.steps[i]))),
    );
    out
}

/// How long `job`'s posts may take together, in milliseconds: they run
/// past the job's own timeout.
pub fn post_ms(job: &ir::Job) -> u64 {
    post_steps(job)
        .into_iter()
        .filter_map(|i| job.steps[i].component.as_option()?.post.as_option())
        .map(|p| p.timeout_ms)
        .fold(0, u64::saturating_add)
}

/// Whether any step of `job` is granted a secret or an OIDC identity:
/// credentials that a host job must not share its runner with.
pub fn has_secrets(job: &ir::Job) -> bool {
    job.steps
        .iter()
        .any(|s| !s.secrets.is_empty() || !s.identities.is_empty())
}

/// Whether `job` holds credentials in a run: a secret, an OIDC identity,
/// or `push:` (which pull requests never get). Such a job uses no cache:
/// another job could have written what it would restore (KIL-197).
pub fn holds_credentials(job: &ir::Job, pull_request: bool) -> bool {
    has_secrets(job) || (!pull_request && job.steps.iter().any(|s| !s.push.is_empty()))
}

/// The name a granted secret's file has in `$HOD_SECRETS`: the secret's
/// own name, or, for a template's grant that the caller mapped to one of
/// its secrets, the template's name for it.
pub fn secret_file(g: &ir::StepSecret) -> &str {
    if g.file.is_empty() { &g.name } else { &g.file }
}

/// A job name that is safe as a file name and in a container name. Plain
/// job names are already, but for the `/` of a template's jobs
/// (`svc/build`), which becomes `.`: a job key can't hold one, so the name
/// stays unique. A matrix instance's, such as `test (linux, 1.22)`,
/// becomes `test.linux-1.22.<hash>`: its values with anything but letters,
/// digits, `_`, `.` and `-` replaced, and a hash of the whole name, so two
/// instances never share one. Only the name is needed, so the engine, the
/// runner and storage agree without the pipeline.
pub fn path_name(name: &str) -> String {
    let Some((key, values)) = name.split_once(" (") else {
        return name.replace('/', ".");
    };
    let key = key.replace('/', ".");
    let values = values.strip_suffix(')').unwrap_or(values);
    let mut safe: String = values
        .split(", ")
        .map(|v| {
            v.chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("-");
    if let Some((i, _)) = safe.char_indices().nth(60) {
        safe.truncate(i);
    }
    // FNV-1a: stable across builds and platforms, unlike std's hasher.
    let hash = name.bytes().fold(0x811c_9dc5_u32, |h, b| {
        (h ^ u32::from(b)).wrapping_mul(0x0100_0193)
    });
    format!("{key}.{safe}.{hash:08x}")
}

#[cfg(feature = "compile")]
/// Compiles and type-checks a pipeline file that uses no local components.
/// `path` is used in messages and stored in the IR. On failure, returns
/// every problem found.
pub fn compile(
    path: &str,
    src: &str,
    checker: &mut hod_cel::Checker,
) -> Result<Pipeline, Diagnostics> {
    compile_with_files(path, src, &NoFiles, checker)
}

#[cfg(feature = "compile")]
/// Compiles and type-checks a pipeline file, reading the components it uses
/// (`uses: ./.hod/components/<name>`) from `files`, the repository at the
/// same commit.
pub fn compile_with_files(
    path: &str,
    src: &str,
    files: &dyn Files,
    checker: &mut hod_cel::Checker,
) -> Result<Pipeline, Diagnostics> {
    compile::compile(path, src, files, None, checker).map(Pipeline::from_ir)
}

#[cfg(feature = "compile")]
/// [`compile_with_files`], with the published components the pipeline uses
/// (`uses: hod/setup-go@v1`): their entries come from `hod.lock` in
/// `files`, and their files from `published`, by digest.
pub fn compile_with_published(
    path: &str,
    src: &str,
    files: &dyn Files,
    published: &Published,
    checker: &mut hod_cel::Checker,
) -> Result<Pipeline, Diagnostics> {
    compile::compile(path, src, files, Some(published), checker).map(Pipeline::from_ir)
}

#[cfg(test)]
mod tests {
    use super::{ir, may_run_on_host, path_name};

    #[test]
    fn input_hosts() {
        use super::input_host;
        for (v, want) in [
            ("https://npm.acme.internal/", "npm.acme.internal"),
            ("https://u:p@Reg.Example.com:8443/a?b#c", "reg.example.com"),
            ("registry.example.com", "registry.example.com"),
            ("registry.example.com:5000", "registry.example.com"),
            ("http://10.0.0.1:80/x", "10.0.0.1"),
            ("ghcr.io/acme/app", "ghcr.io"),
        ] {
            assert_eq!(input_host(v).as_deref(), Some(want), "{v}");
        }
        for v in [
            "",
            "https://",
            "*.example.com",
            "https://*.x.com/",
            "a b",
            "https://[::1]/",
            ".x.com",
        ] {
            assert!(input_host(v).is_none(), "{v}");
        }
    }

    #[test]
    fn host_jobs_name_macos_or_windows_and_have_no_literal_image() {
        use ir::__buffa::oneof::template_part::Part;
        let job = |runs_on: &[&str], image: Option<Part>| ir::Job {
            runs_on: runs_on.iter().map(|l| l.to_string()).collect(),
            image: image
                .map(|p| ir::Template {
                    parts: vec![ir::TemplatePart {
                        part: Some(p),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        let expr = || {
            Part::Expr(Box::new(ir::Expr {
                source: "vars.image".into(),
                ..Default::default()
            }))
        };
        assert!(may_run_on_host(&job(&["macos"], None)));
        assert!(may_run_on_host(&job(&["windows", "gpu"], None)));
        assert!(may_run_on_host(&job(&["macos"], Some(expr()))));
        assert!(!may_run_on_host(&job(
            &["macos"],
            Some(Part::Literal("alpine:3.22".into()))
        )));
        assert!(!may_run_on_host(&job(&["linux"], None)));
        assert!(!may_run_on_host(&job(&[], None)));
    }

    #[test]
    fn path_names_are_safe_and_distinct() {
        assert_eq!(path_name("build"), "build");
        assert_eq!(path_name("svc/build"), "svc.build");
        assert!(path_name("svc/build (linux)").starts_with("svc.build.linux."));
        let a = path_name("test (linux, 1.22)");
        assert!(a.starts_with("test.linux-1.22."), "{a}");
        let b = path_name("test (node:20, ubuntu/22.04)");
        assert!(b.starts_with("test.node_20-ubuntu_22.04."), "{b}");
        assert_ne!(path_name("t (a/b)"), path_name("t (a:b)"));
        assert_eq!(a, path_name("test (linux, 1.22)"), "stable");
    }
}
