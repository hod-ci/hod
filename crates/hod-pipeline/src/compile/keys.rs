//! The keys each mapping of `.hod/pipeline.yaml` accepts, and the values
//! of its enums, in one place: the compiler checks against them, and the
//! JSON Schema's tests (`schema/pipeline.json`) compare the schema to them.
//!
//! A `*_FUTURE` list holds keys from the design that v0 rejects with "not
//! supported in v0 yet" instead of "unknown key".

/// The top level of a pipeline.
pub const TOP_KEYS: &[&str] = &["version", "on", "vars", "concurrency", "jobs"];
/// Planned, not in v0: "not supported in v0 yet".
pub const TOP_FUTURE: &[&str] = &["inputs", "registries"];

/// The events in `on:`.
pub const TRIGGER_KEYS: &[&str] = &["push", "pull_request"];
/// Planned, not in v0: "not supported in v0 yet".
pub const TRIGGER_FUTURE: &[&str] = &["manual", "api"];

/// `on.push`'s filters.
pub const PUSH_KEYS: &[&str] = &["branches", "tags"];
/// Planned, not in v0: "not supported in v0 yet".
pub const PUSH_FUTURE: &[&str] = &["paths", "paths-ignore"];

/// `on.pull_request`'s filters.
pub const PULL_REQUEST_KEYS: &[&str] = &["branches"];
/// Planned, not in v0: "not supported in v0 yet".
pub const PULL_REQUEST_FUTURE: &[&str] = &["paths", "paths-ignore", "types"];

/// A job.
pub const JOB_KEYS: &[&str] = &[
    "needs",
    "runs-on",
    "image",
    "if",
    "env",
    "docker",
    "cache",
    "fresh",
    "steps",
    "matrix",
    "fail_fast",
    "max_parallel",
    "concurrency",
    "timeout",
    "retry",
    "allow_failure",
    "services",
    "secrets",
    "identity",
    "guards",
];
/// Planned, not in v0: "not supported in v0 yet".
pub const JOB_FUTURE: &[&str] = &["environment", "resources", "checkout", "post"];

/// A job that uses a template: the keys its caller may set.
pub const CALLER_KEYS: &[&str] = &["uses", "with", "needs", "if", "matrix", "secrets"];

/// A job with `from:`, a job group: the keys its entry may set
/// (design/job-groups.md).
pub const GROUP_KEYS: &[&str] = &["from", "needs", "if", "matrix"];

/// The top level of a group file under `.hod/jobs/`.
pub const GROUP_FILE_KEYS: &[&str] = &["jobs"];

/// A step.
pub const STEP_KEYS: &[&str] = &[
    "id",
    "uses",
    "with",
    "name",
    "run",
    "dir",
    "env",
    "if",
    "cache",
    "files",
    "outputs",
    "push",
    "timeout",
    "allow_failure",
    "secrets",
    "identity",
];
/// Planned, not in v0: "not supported in v0 yet".
pub const STEP_FUTURE: &[&str] = &["reports", "annotate", "image"];

/// `concurrency:`, at the top level and on a job.
pub const CONCURRENCY_KEYS: &[&str] = &["group", "policy"];

/// `concurrency.policy`'s values; `allow` only at the top level.
pub const CONCURRENCY_POLICIES: &[&str] =
    &["buffer_all", "buffer_one", "skip", "cancel_other", "allow"];

/// A `retry:` rule.
pub const RETRY_KEYS: &[&str] = &["when", "exit_codes", "max"];

/// A retry rule's `when` values.
pub const RETRY_WHEN: &[&str] = &["failure", "timeout", "error", "oom"];

/// `allow_failure:` as a mapping.
pub const ALLOW_FAILURE_KEYS: &[&str] = &["exit_codes"];

/// A service, as a mapping.
pub const SERVICE_KEYS: &[&str] = &["image", "env", "command", "entrypoint", "ports", "ready"];

/// A service's `ready:`, as a mapping.
pub const READY_KEYS: &[&str] = &["run", "timeout"];

/// An entry of a job's `cache:` that isn't a preset name.
pub const CACHE_ENTRY_KEYS: &[&str] = &["paths", "key_files"];

/// A step's `cache:`.
pub const STEP_CACHE_KEYS: &[&str] = &["inputs"];

/// A `secrets:` grant, as a mapping: the server's secret, the name the step
/// sees it by (its file in `$HOD_SECRETS`), and a variable it's also put in.
pub const SECRET_KEYS: &[&str] = &["name", "env", "as"];

/// An `identity:` grant.
pub const IDENTITY_KEYS: &[&str] = &["name", "audience"];

/// An entry of a job's `guards:`.
pub const GUARD_KEYS: &[&str] = &["uses", "with"];

/// The types a step's `outputs:` may declare, as CEL writes them.
pub const OUTPUT_TYPES: &[&str] = &["string", "bool", "int", "list(string)"];

/// CEL's reserved words: an output or step id can't be named one, since
/// `jobs.x.outputs.<name>` wouldn't parse.
pub const CEL_RESERVED: &[&str] = &[
    "true",
    "false",
    "null",
    "in",
    "as",
    "break",
    "const",
    "continue",
    "else",
    "for",
    "function",
    "if",
    "import",
    "let",
    "loop",
    "package",
    "namespace",
    "return",
    "var",
    "void",
    "while",
];
