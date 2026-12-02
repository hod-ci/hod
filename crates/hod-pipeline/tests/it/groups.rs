//! Compiling pipelines split into job groups (`from:`,
//! design/job-groups.md), with the repository's files in memory.

use std::collections::HashMap;

use hod_cel::Checker;
use hod_pipeline::{Decision, MapFiles, Pipeline, compile_with_files, decide_job, ir};

fn checker() -> Checker {
    Checker::new(hod_proto::DESCRIPTOR_SET).expect("checker")
}

/// Unit and integration tests; integration reads unit's output by its
/// short name.
pub(crate) const TEST: &str = r#"jobs:
  unit:
    image: rust:1.91
    steps:
      - run: cargo test
        outputs: {coverage: int}
  integration:
    needs: [unit]
    if: jobs.unit.outputs.coverage > 50 && jobs["unit"].result == "success"
    env: {COV: '${{ jobs.unit.outputs.coverage }}'}
    steps: [{run: ./integration.sh}]
"#;

/// Two lint files, one group: `eslint` needs `clippy` from the other file.
pub(crate) const LINT_RUST: &str = "jobs:\n  clippy:\n    steps: [{run: cargo clippy}]\n  fmt:\n    steps: [{run: cargo fmt --check}]\n";
pub(crate) const LINT_JS: &str =
    "jobs:\n  eslint:\n    needs: [clippy]\n    steps: [{run: npx eslint .}]\n";

/// A file in the repository: path, contents.
type File = (&'static str, &'static str);

fn files(extra: &[File]) -> MapFiles {
    let mut f = MapFiles::default();
    f.insert(".hod/jobs/test.yaml", TEST, false);
    f.insert(".hod/jobs/lint/rust.yaml", LINT_RUST, false);
    f.insert(".hod/jobs/lint/js.yml", LINT_JS, false);
    for (path, contents) in extra {
        f.insert(path, *contents, false);
    }
    f
}

fn compile(src: &str, files: &MapFiles) -> Result<Pipeline, String> {
    compile_with_files(".hod/pipeline.yaml", src, files, &mut checker()).map_err(|d| d.to_string())
}

fn error(src: &str, files: &MapFiles) -> String {
    match compile(src, files) {
        Ok(_) => panic!("compiled"),
        Err(e) => e,
    }
}

fn job<'a>(p: &'a Pipeline, name: &str) -> &'a ir::Job {
    p.ir.jobs
        .iter()
        .find(|j| j.name == name)
        .unwrap_or_else(|| {
            let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
            panic!("no job {name}; jobs are {names:?}")
        })
}

fn names(p: &Pipeline) -> Vec<&str> {
    p.ir.jobs.iter().map(|j| j.name.as_str()).collect()
}

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: ./plan.sh
        outputs: {run_checks: bool}
  lint:
    from:
      - ./.hod/jobs/lint/rust.yaml
      - ./.hod/jobs/lint/js.yml
    needs: [plan]
    if: jobs.plan.outputs.run_checks
  test:
    from: ./.hod/jobs/test.yaml
    needs: [lint]
  report:
    needs: [test]
    env: {COV: '${{ jobs["test/unit"].outputs.coverage }}'}
    steps: [{run: echo "$COV"}]
"#;

fn push_main() -> ir::Event {
    ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        r#ref: "refs/heads/main".into(),
        ..Default::default()
    }
}

#[test]
fn a_group_makes_its_jobs() {
    let p = compile(PIPELINE, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(
        names(&p),
        [
            "lint/clippy",
            "lint/eslint",
            "lint/fmt",
            "plan",
            "report",
            "test/integration",
            "test/unit"
        ]
    );

    // Where each job comes from, for hod plan; locations in its file.
    let clippy = job(&p, "lint/clippy");
    let t = clippy.template.as_option().unwrap();
    assert_eq!(
        (t.key.as_str(), t.job.as_str(), t.origin.as_str()),
        ("lint", "clippy", "./.hod/jobs/lint/rust.yaml")
    );
    assert!(!t.published.is_set());
    assert_eq!(
        clippy.location.as_option().unwrap().file,
        ".hod/jobs/lint/rust.yaml"
    );
    assert_eq!(
        clippy.steps[0].location.as_option().unwrap().file,
        ".hod/jobs/lint/rust.yaml"
    );
    assert_eq!(
        job(&p, "lint/eslint").template.as_option().unwrap().origin,
        "./.hod/jobs/lint/js.yml"
    );

    // The entry's needs apply to every job; a sibling in another file of
    // the group is named by its short name.
    assert_eq!(clippy.needs, ["plan"]);
    assert_eq!(job(&p, "lint/eslint").needs, ["lint/clippy", "plan"]);
    // Needing a group waits for all of its jobs.
    assert_eq!(
        job(&p, "test/unit").needs,
        ["lint/clippy", "lint/fmt", "lint/eslint"]
    );
    assert_eq!(
        job(&p, "test/integration").needs,
        ["test/unit", "lint/clippy", "lint/fmt", "lint/eslint"]
    );
    assert_eq!(job(&p, "report").needs, ["test/unit", "test/integration"]);

    // The entry's if: is ANDed into each job's.
    assert_eq!(
        clippy.condition.as_option().unwrap().source,
        "jobs.plan.outputs.run_checks"
    );

    // Short names are stored as full ones, which runs evaluate.
    let integration = job(&p, "test/integration");
    assert_eq!(
        integration.condition.as_option().unwrap().source,
        r#"jobs["test/unit"].outputs.coverage > 50 && jobs["test/unit"].result == "success""#
    );
    let cov = integration.env.get("COV").unwrap();
    let Some(ir::__buffa::oneof::template_part::Part::Expr(x)) = &cov.parts[0].part else {
        panic!("{cov:?}");
    };
    assert_eq!(x.source, r#"jobs["test/unit"].outputs.coverage"#);
}

#[test]
fn group_jobs_read_outputs_and_results_by_full_name() {
    let p = compile(PIPELINE, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let read = |n: &str| p.outputs_read(job(&p, n));
    assert_eq!(
        read("test/integration"),
        [("test/unit".to_string(), "coverage".to_string())]
    );
    assert_eq!(
        read("lint/fmt"),
        [("plan".to_string(), "run_checks".to_string())]
    );
    assert_eq!(
        read("report"),
        [("test/unit".to_string(), "coverage".to_string())]
    );

    let ev = push_main();
    let vars = p.eval_vars(&ev).unwrap();
    let ok = |outputs: &[(&str, &str, &str)]| {
        let mut r = ir::JobResult {
            result: "success".into(),
            ..Default::default()
        };
        for (name, ty, raw) in outputs {
            let v = hod_pipeline::outputs::parse(ty, raw.as_bytes()).unwrap();
            r.outputs.insert((*name).to_string(), v);
        }
        r
    };
    let mut results = HashMap::from([
        ("plan".to_string(), ok(&[("run_checks", "bool", "true")])),
        ("lint/clippy".to_string(), ok(&[])),
        ("lint/fmt".to_string(), ok(&[])),
        ("lint/eslint".to_string(), ok(&[])),
        ("test/unit".to_string(), ok(&[("coverage", "int", "80")])),
    ]);
    let integration = job(&p, "test/integration");
    assert!(
        matches!(
            decide_job(&p, integration, &ev, &vars, &results),
            Decision::Run
        ),
        "coverage 80 runs it"
    );
    results.insert("test/unit".into(), ok(&[("coverage", "int", "20")]));
    assert!(
        matches!(
            decide_job(&p, integration, &ev, &vars, &results),
            Decision::Skip(..)
        ),
        "coverage 20 skips it"
    );
    // The entry's if: reads plan's outputs.
    results.insert("plan".into(), ok(&[("run_checks", "bool", "false")]));
    assert!(matches!(
        decide_job(&p, job(&p, "lint/fmt"), &ev, &vars, &results),
        Decision::Skip(..)
    ));
}

#[test]
fn a_group_takes_the_entrys_matrix() {
    let src = r#"version: 0
on: [push]
jobs:
  test:
    from: ./.hod/jobs/test.yaml
    matrix: {os: [linux, macos]}
  after:
    needs: [test]
    steps: [{run: x}]
"#;
    let p = compile(src, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(
        names(&p),
        [
            "after",
            "test/integration (linux)",
            "test/integration (macos)",
            "test/unit (linux)",
            "test/unit (macos)"
        ]
    );
    // An inner need waits for every instance of the needed job.
    assert_eq!(job(&p, "test/integration (linux)").needs, ["test/unit"]);
    assert_eq!(
        job(&p, "test/unit (macos)").matrix.as_option().unwrap().job,
        "test/unit"
    );
    assert_eq!(job(&p, "after").needs, ["test/unit", "test/integration"]);
}

/// One file in two groups: each gets its own names, `if:` and needs.
#[test]
fn a_file_shared_by_two_groups() {
    let src = r#"version: 0
on: [push, pull_request]
jobs:
  lint-pr:
    from: ./.hod/jobs/lint/rust.yaml
    if: event.type == "pull_request"
  lint-main:
    from: ./.hod/jobs/lint/rust.yaml
    if: event.branch == "main"
"#;
    let p = compile(src, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(
        names(&p),
        [
            "lint-main/clippy",
            "lint-main/fmt",
            "lint-pr/clippy",
            "lint-pr/fmt"
        ]
    );
    assert_eq!(
        job(&p, "lint-pr/fmt").condition.as_option().unwrap().source,
        r#"event.type == "pull_request""#
    );

    // Its errors are reported once, naming each group's job.
    let bad = "jobs:\n  a:\n    image: 1\n    if: event.nope\n    steps: [{run: x}]\n";
    let src = r#"version: 0
on: [push]
jobs:
  x:
    from: ./.hod/jobs/bad.yaml
  y:
    from: ./.hod/jobs/bad.yaml
"#;
    let err = error(src, &files(&[(".hod/jobs/bad.yaml", bad)]));
    assert_eq!(
        err.matches("event.nope").count(),
        1,
        "the error is reported once:\n{err}"
    );
    assert!(
        err.contains(".hod/jobs/bad.yaml:4:") && err.contains("(also in job y/a)"),
        "{err}"
    );
}

#[test]
fn group_files_may_be_links_inside_jobs() {
    let mut f = files(&[]);
    f.insert_link(".hod/jobs/alias.yaml", "test.yaml");
    f.insert_link(".hod/jobs/shared", "../shared");
    f.insert(".hod/shared/x.yaml", TEST, false);
    f.insert_link(".hod/jobs/out.yaml", "../other.yaml");
    f.insert(".hod/other.yaml", TEST, false);
    let src = "version: 0\non: [push]\njobs:\n  t:\n    from: ./.hod/jobs/alias.yaml\n";
    let p = compile(src, &f).unwrap_or_else(|d| panic!("{d}"));
    let unit = job(&p, "t/unit");
    // The origin is the path as written; locations are where the text is.
    assert_eq!(
        unit.template.as_option().unwrap().origin,
        "./.hod/jobs/alias.yaml"
    );
    assert_eq!(
        unit.location.as_option().unwrap().file,
        ".hod/jobs/test.yaml"
    );

    for (path, want) in [
        (
            "./.hod/jobs/out.yaml",
            "links to .hod/other.yaml, outside ./.hod/jobs/",
        ),
        (
            "./.hod/jobs/shared/x.yaml",
            "links to .hod/shared/x.yaml, outside ./.hod/jobs/",
        ),
    ] {
        let src = format!("version: 0\non: [push]\njobs:\n  t:\n    from: {path}\n");
        let err = error(&src, &f);
        assert!(err.contains(want), "{path}: {err}");
    }
}

#[test]
fn limits() {
    let mut f = MapFiles::default();
    let mut src = String::from("version: 0\non: [push]\njobs:\n");
    for i in 0..=hod_pipeline::MAX_GROUP_FILES {
        f.insert(
            &format!(".hod/jobs/g{i}.yaml"),
            "jobs:\n  a:\n    steps: [{run: x}]\n",
            false,
        );
        src.push_str(&format!("  g{i}:\n    from: ./.hod/jobs/g{i}.yaml\n"));
    }
    let err = error(&src, &f);
    assert!(
        err.contains("a pipeline can use at most 64 group files"),
        "{err}"
    );

    let big = format!(
        "jobs:\n  a:\n    steps: [{{run: x}}]\n#{}\n",
        "x".repeat(hod_pipeline::MAX_GROUP_FILE_BYTES)
    );
    let mut f = MapFiles::default();
    f.insert(".hod/jobs/big.yaml", big, false);
    let err = error(
        "version: 0\non: [push]\njobs:\n  b:\n    from: ./.hod/jobs/big.yaml\n",
        &f,
    );
    assert!(err.contains("is larger than 1048576 bytes"), "{err}");
}

#[test]
fn a_group_job_uses_step_components() {
    let setup = "name: setup\nruns: job\nentrypoint: setup.sh\nshell: sh\n";
    let g = "jobs:\n  a:\n    steps: [{uses: ./.hod/components/setup}]\n";
    let f = files(&[
        (".hod/components/setup/component.yaml", setup),
        (".hod/components/setup/setup.sh", "true\n"),
        (".hod/jobs/g.yaml", g),
    ]);
    let src = "version: 0\non: [push]\njobs:\n  g:\n    from: ./.hod/jobs/g.yaml\n";
    let p = compile(src, &f).unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(
        job(&p, "g/a").steps[0]
            .component
            .as_option()
            .unwrap()
            .origin,
        "./.hod/components/setup"
    );
}

#[test]
fn a_group_job_has_its_own_secrets() {
    let g = "jobs:\n  a:\n    secrets: [TOKEN]\n    steps: [{run: x, secrets: [OTHER]}]\n";
    let f = files(&[(".hod/jobs/g.yaml", g)]);
    let src = "version: 0\non: [push]\njobs:\n  g:\n    from: ./.hod/jobs/g.yaml\n";
    let p = compile(src, &f).unwrap_or_else(|d| panic!("{d}"));
    let a = job(&p, "g/a");
    let mut granted: Vec<&str> = a.steps[0].secrets.iter().map(|g| g.name.as_str()).collect();
    granted.sort_unstable();
    assert_eq!(granted, ["OTHER", "TOKEN"]);
}

#[test]
fn the_plan_shows_the_group_file() {
    let p = compile(PIPELINE, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let plan = hod_pipeline::plan::plan(&p, &push_main())
        .unwrap()
        .to_string();
    assert!(
        plan.contains("test/unit") && plan.contains("from ./.hod/jobs/test.yaml"),
        "{plan}"
    );
}

/// Each case: the pipeline's jobs, extra files, and substrings the
/// errors must contain.
const ERROR_CASES: &[(&str, &str, &[File], &[&str])] = &[
    (
        "a key set on the entry",
        "  t:\n    from: ./.hod/jobs/test.yaml\n    image: alpine\n    with: {a: b}\n    colour: red\n",
        &[],
        &[
            "job t: a group's jobs are set in its files: put image on the jobs in ./.hod/jobs/test.yaml; next to from: a job sets only needs, if, matrix",
            "job t: a group's jobs are set in its files: put with on the jobs in ./.hod/jobs/test.yaml",
            r#"job t: unknown key "colour""#,
        ],
    ),
    (
        "from with uses",
        "  t:\n    from: ./.hod/jobs/test.yaml\n    uses: ./.hod/components/x\n",
        &[],
        &["job t: from: and uses: can't be on one job"],
    ),
    (
        "a path not starting with ./",
        "  t:\n    from: .hod/jobs/test.yaml\n",
        &[],
        &[
            "job t: from: \".hod/jobs/test.yaml\": write a group file's path from the repository root, starting with ./",
        ],
    ),
    (
        "a path outside .hod/jobs",
        "  t:\n    from: ./ci/test.yaml\n",
        &[],
        &["job t: from: \"./ci/test.yaml\": group files are under ./.hod/jobs/"],
    ),
    (
        "a path with ..",
        "  t:\n    from: ./.hod/jobs/../pipeline.yaml\n",
        &[],
        &["can't use \"..\""],
    ),
    (
        "not yaml",
        "  t:\n    from: ./.hod/jobs/test.json\n",
        &[],
        &["a group file is a .yaml or .yml file"],
    ),
    (
        "a file named only .yaml",
        "  t:\n    from: ./.hod/jobs/.yaml\n",
        &[],
        &["a group file is a .yaml or .yml file"],
    ),
    (
        "a path listed twice, once unnormalised",
        "  t:\n    from: [./.hod/jobs/test.yaml, ./.hod//jobs/./test.yaml]\n",
        &[],
        &["job t: from: ./.hod/jobs/test.yaml is listed twice"],
    ),
    (
        "a missing file",
        "  t:\n    from: ./.hod/jobs/nope.yaml\n",
        &[],
        &["job t: from: ./.hod/jobs/nope.yaml doesn't exist"],
    ),
    (
        "a directory",
        "  t:\n    from: ./.hod/jobs/lint.yaml\n",
        &[(".hod/jobs/lint.yaml/x", "")],
        &["job t: from: ./.hod/jobs/lint.yaml isn't a file"],
    ),
    (
        "an empty from list",
        "  t:\n    from: []\n",
        &[],
        &["job t: from: name at least one file"],
    ),
    (
        "a file with no jobs",
        "  t:\n    from: ./.hod/jobs/empty.yaml\n",
        &[(".hod/jobs/empty.yaml", "jobs: {}\n")],
        &["job t: from: ./.hod/jobs/empty.yaml has no jobs"],
    ),
    (
        "other top-level keys in a group file",
        "  t:\n    from: ./.hod/jobs/top.yaml\n",
        &[(
            ".hod/jobs/top.yaml",
            "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n",
        )],
        &[
            ".hod/jobs/top.yaml:1:1: group file: unknown key \"version\"; a group file has only jobs:",
            "group file: unknown key \"on\"",
        ],
    ),
    (
        "a group file without jobs:",
        "  t:\n    from: ./.hod/jobs/none.yaml\n",
        &[(".hod/jobs/none.yaml", "a:\n  steps: [{run: x}]\n")],
        &["group file: missing required key \"jobs\""],
    ),
    (
        "invalid YAML in a group file",
        "  t:\n    from: ./.hod/jobs/bad.yaml\n",
        &[(".hod/jobs/bad.yaml", "jobs: [\n")],
        &[".hod/jobs/bad.yaml:", "invalid YAML"],
    ),
    (
        "an invalid job name in a group file",
        "  t:\n    from: ./.hod/jobs/n.yaml\n",
        &[(".hod/jobs/n.yaml", "jobs:\n  a.b:\n    steps: [{run: x}]\n")],
        &[r#"jobs: "a.b" is not a valid job name"#],
    ),
    (
        "the same job in two files of one group",
        "  lint:\n    from: [./.hod/jobs/lint/rust.yaml, ./.hod/jobs/fmt.yaml]\n",
        &[(
            ".hod/jobs/fmt.yaml",
            "jobs:\n  fmt:\n    steps: [{run: x}]\n",
        )],
        &[
            ".hod/jobs/fmt.yaml:2:3: job lint: job \"fmt\" is in both ./.hod/jobs/lint/rust.yaml and ./.hod/jobs/fmt.yaml",
        ],
    ),
    (
        "a nested group",
        "  t:\n    from: ./.hod/jobs/nest.yaml\n",
        &[(
            ".hod/jobs/nest.yaml",
            "jobs:\n  a:\n    from: ./.hod/jobs/test.yaml\n    steps: [{run: x}]\n",
        )],
        &["job t/a: from: a group's job can't be a group; groups don't nest"],
    ),
    (
        "a template in a group file",
        "  t:\n    from: ./.hod/jobs/tmpl.yaml\n",
        &[(
            ".hod/jobs/tmpl.yaml",
            "jobs:\n  a:\n    uses: ./.hod/components/lint\n    steps: [{run: x}]\n",
        )],
        &[
            "job t/a: uses: a group's job can't use a template: call the template from a job in .hod/pipeline.yaml",
        ],
    ),
    (
        "a matrix on the entry and on a job",
        "  t:\n    from: ./.hod/jobs/m.yaml\n    matrix: {os: [a, b]}\n",
        &[(
            ".hod/jobs/m.yaml",
            "jobs:\n  a:\n    matrix: {v: [1, 2]}\n    steps: [{run: x}]\n",
        )],
        &[
            "job t/a: matrix: the group has a matrix:, which applies to each of the group's jobs, so they can't have their own",
        ],
    ),
    (
        "an entry need that a sibling's short name hides",
        "  unit:\n    steps: [{run: x}]\n  t:\n    from: ./.hod/jobs/test.yaml\n    needs: [unit]\n",
        &[],
        &[
            r#"job t: needs "unit", but its own job t/unit is also called "unit" inside, where jobs.unit would mean that one; rename one of them"#,
        ],
    ),
    (
        "a group that needs itself",
        "  t:\n    from: ./.hod/jobs/test.yaml\n    needs: [t]\n",
        &[],
        &["job t: needs itself"],
    ),
    (
        "an inner need on an unknown job",
        "  t:\n    from: ./.hod/jobs/n.yaml\n",
        &[(
            ".hod/jobs/n.yaml",
            "jobs:\n  a:\n    needs: [nope]\n    steps: [{run: x}]\n",
        )],
        &[r#".hod/jobs/n.yaml:2:3: job t/a: needs unknown job "nope""#],
    ),
    (
        "reading a sibling that isn't needed",
        "  t:\n    from: ./.hod/jobs/r.yaml\n",
        &[(
            ".hod/jobs/r.yaml",
            "jobs:\n  a:\n    steps: [{run: x}]\n  b:\n    if: jobs.a.result == \"success\"\n    steps: [{run: x}]\n",
        )],
        &[r#"job t/b: if: jobs["t/a"] is only available to jobs that need "t/a"; add it to needs"#],
    ),
    (
        "inputs in a group file",
        "  t:\n    from: ./.hod/jobs/i.yaml\n",
        &[(
            ".hod/jobs/i.yaml",
            "jobs:\n  a:\n    if: inputs.x\n    steps: [{run: x}]\n",
        )],
        &["inputs.x: inputs.* exist only in a template's component.yaml"],
    ),
    (
        "an error in a group file points at it",
        "  t:\n    from: ./.hod/jobs/e.yaml\n",
        &[(
            ".hod/jobs/e.yaml",
            "jobs:\n  a:\n    if: event.nope\n    steps: [{run: x}]\n",
        )],
        &[".hod/jobs/e.yaml:3:"],
    ),
];

#[test]
fn group_errors() {
    for (name, jobs, extra, want) in ERROR_CASES {
        let src = format!("version: 0\non: [push]\njobs:\n{jobs}");
        let err = match compile(&src, &files(extra)) {
            Ok(_) => panic!("{name}: compiled"),
            Err(e) => e,
        };
        for w in *want {
            assert!(err.contains(w), "{name}: missing {w:?} in:\n{err}");
        }
    }
}

/// A group's job may need a job of another group by its full name.
#[test]
fn a_group_job_needs_another_groups_job() {
    let g = "jobs:\n  a:\n    needs: [test/unit]\n    if: jobs[\"test/unit\"].result == \"success\"\n    steps: [{run: x}]\n";
    let src = "version: 0\non: [push]\njobs:\n  test:\n    from: ./.hod/jobs/test.yaml\n  g:\n    from: ./.hod/jobs/g.yaml\n";
    let p = compile(src, &files(&[(".hod/jobs/g.yaml", g)])).unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(job(&p, "g/a").needs, ["test/unit"]);
}

/// The components group files use, and guards, count as the pipeline's,
/// for the lock and for fetching (KIL-194).
#[test]
fn group_files_and_guards_are_scanned_for_components() {
    let src = r#"version: 0
on: [push]
jobs:
  a:
    from: [./.hod/jobs/a.yaml, ./.hod//jobs/linked.yaml, ./elsewhere.yaml]
  b:
    from: ./.hod/jobs/a.yaml
  c:
    guards: [{uses: hod/guard@v1}, {uses: ./.hod/components/g}]
    steps: [{run: x}]
"#;
    assert_eq!(
        hod_pipeline::group_refs(src),
        [".hod/jobs/a.yaml", ".hod/jobs/linked.yaml"]
    );
    assert_eq!(
        hod_pipeline::component_refs(src),
        [".hod/components/g"],
        "a local guard is fetched"
    );
    let a = "jobs:\n  x:\n    steps: [{uses: hod/tool@v1}, {uses: ./.hod/components/t}]\n";
    let real = "jobs:\n  y:\n    guards: [{uses: acme/scan@v2}]\n    steps: [{run: x}]\n";
    let t = "name: t\nruns: job\nentrypoint: t.sh\nshell: sh\n";
    let mut f = MapFiles::default();
    f.insert(".hod/jobs/a.yaml", a, false);
    f.insert(".hod/jobs/real.yaml", real, false);
    f.insert_link(".hod/jobs/linked.yaml", "real.yaml");
    f.insert(".hod/components/t/component.yaml", t, false);
    assert_eq!(
        hod_pipeline::published_refs_with(src, &f),
        ["hod/guard@v1", "hod/tool@v1", "acme/scan@v2"]
    );
}

/// A local template's `component.yaml` reached through a link is read
/// for its components too.
#[test]
fn a_linked_component_manifest_is_scanned() {
    let t = "name: t\njobs:\n  j:\n    steps: [{uses: hod/tool@v1}]\n";
    let mut f = MapFiles::default();
    f.insert("shared/t/component.yaml", t, false);
    f.insert_link(".hod/components/t", "../../shared/t");
    let src = "version: 0\non: [push]\njobs:\n  x:\n    uses: ./.hod/components/t\n";
    assert_eq!(hod_pipeline::published_refs_with(src, &f), ["hod/tool@v1"]);
}

/// docs/examples/groups compiles from disk, with the names the reference
/// lists.
#[test]
fn the_example_compiles() {
    let root = format!("{}/../../docs/examples/groups", env!("CARGO_MANIFEST_DIR"));
    let src = std::fs::read_to_string(format!("{root}/.hod/pipeline.yaml")).unwrap();
    let files = hod_pipeline::FsFiles::new(std::path::Path::new(&root));
    let p = compile_with_files(".hod/pipeline.yaml", &src, &files, &mut checker())
        .unwrap_or_else(|d| panic!("{d}"));
    assert_eq!(
        names(&p),
        [
            "lint/clippy",
            "lint/eslint",
            "lint/fmt",
            "plan",
            "release/publish",
            "test/integration (1.90)",
            "test/integration (1.91)",
            "test/unit (1.90)",
            "test/unit (1.91)",
        ]
    );
    assert_eq!(
        job(&p, "test/integration (1.91)")
            .condition
            .as_option()
            .unwrap()
            .source,
        r#"jobs["test/unit"].outputs.has_tests"#
    );
}
