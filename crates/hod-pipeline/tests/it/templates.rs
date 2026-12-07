//! Compiling pipelines whose jobs come from templates (job-level `uses:`,
//! design/components.md, section 9), with the repository's files in
//! memory.

use std::collections::HashMap;

use hod_cel::Checker;
use hod_pipeline::{MapFiles, Pipeline, compile_with_files, ir};

fn checker() -> Checker {
    Checker::new(hod_proto::DESCRIPTOR_SET).expect("checker")
}

/// A two-job template with every kind of input, a steps input and a
/// secret.
const SERVICE: &str = r#"name: rust-service
inputs:
  toolchain: {type: string, default: stable}
  release: {type: bool, default: "false"}
  features: {type: list(string), default: []}
  test: {type: steps, default: []}
secrets: [registry]
jobs:
  build:
    image: 'rust:${{ inputs.toolchain }}'
    env:
      FEATURES: '${{ inputs.features.join(",") }}'
    steps:
      - id: compile
        run: cargo build
        outputs: {version: string}
      - steps: ${{ inputs.test }}
  publish:
    needs: [build]
    if: inputs.release
    steps:
      - run: cargo publish
        secrets: [registry]
"#;

/// A one-job template.
const LINT: &str = r#"name: lint
inputs: {strict: {type: bool, default: "true"}}
jobs:
  lint:
    env: {STRICT: '${{ inputs.strict }}'}
    steps: [{run: cargo clippy}]
"#;

/// A step component a template's step uses.
const SETUP: &str = r#"name: setup
runs: job
entrypoint: setup.sh
shell: sh
needs: {secrets: [registry]}
"#;

/// A file in the repository: path, contents.
type File = (&'static str, &'static str);

fn files(extra: &[File]) -> MapFiles {
    let mut f = MapFiles::default();
    f.insert(
        ".hod/components/rust-service/component.yaml",
        SERVICE,
        false,
    );
    f.insert(".hod/components/lint/component.yaml", LINT, false);
    f.insert(".hod/components/setup/component.yaml", SETUP, false);
    f.insert(".hod/components/setup/setup.sh", "true\n", false);
    for (path, contents) in extra {
        f.insert(path, *contents, false);
    }
    f
}

fn compile(src: &str, files: &MapFiles) -> Result<Pipeline, String> {
    compile_with_files(".hod/pipeline.yaml", src, files, &mut checker()).map_err(|d| d.to_string())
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

const PIPELINE: &str = r#"version: 0
on: [push]
jobs:
  lint:
    uses: ./.hod/components/lint
  svc:
    uses: ./.hod/components/rust-service
    needs: [lint]
    if: event.branch == "main"
    with:
      toolchain: '1.${{ 80 + 2 }}'
      release: true
      test:
        - run: cargo test
          name: tests
        - run: echo "$V"
          env: {V: '${{ steps.compile.outputs.version }}'}
    secrets: {registry: CRATES_TOKEN}
  report:
    needs: [svc]
    env:
      V: '${{ jobs["svc/build"].outputs.version }}'
    steps: [{run: echo "$V"}]
"#;

#[test]
fn a_template_makes_its_jobs() {
    let p = compile(PIPELINE, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["lint/lint", "report", "svc/build", "svc/publish"]);

    // A one-job template's job is named <key>/<job> too.
    let lint = job(&p, "lint/lint");
    let t = lint.template.as_option().unwrap();
    assert_eq!(
        (t.key.as_str(), t.job.as_str(), t.origin.as_str()),
        ("lint", "lint", "./.hod/components/lint")
    );

    let build = job(&p, "svc/build");
    let t = build.template.as_option().unwrap();
    assert_eq!((t.key.as_str(), t.job.as_str()), ("svc", "build"));
    assert_eq!(
        build.location.as_option().unwrap().file,
        ".hod/components/rust-service/component.yaml"
    );
    // The caller's needs apply to every job; siblings are renamed.
    assert_eq!(build.needs, ["lint/lint"]);
    let publish = job(&p, "svc/publish");
    assert_eq!(publish.needs, ["svc/build", "lint/lint"]);
    // A need on the caller's key waits for all of its jobs.
    assert_eq!(job(&p, "report").needs, ["svc/build", "svc/publish"]);

    // The caller's steps are placed, in the pipeline's file.
    let steps: Vec<&str> = build.steps.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(steps, ["cargo build", "tests", "echo \"$V\""]);
    assert_eq!(
        build.steps[0].location.as_option().unwrap().file,
        ".hod/components/rust-service/component.yaml"
    );
    assert_eq!(build.steps[1].location.as_option().unwrap().file, "");

    // The caller's if: is ANDed into each job's.
    assert_eq!(
        publish.condition.as_option().unwrap().source,
        r#"(event.branch == "main") && (inputs.release)"#
    );
    assert_eq!(
        build.condition.as_option().unwrap().source,
        r#"event.branch == "main""#
    );

    // The template's secret is renamed to the caller's; its file keeps
    // the template's name.
    let g = &publish.steps[0].secrets[0];
    assert_eq!(
        (g.name.as_str(), hod_pipeline::secret_file(g)),
        ("CRATES_TOKEN", "registry")
    );

    // Inputs are kept as given, defaults filled in, and read at run time.
    let inputs: Vec<(&str, &str)> = build
        .inputs
        .iter()
        .map(|i| (i.name.as_str(), i.r#type.as_str()))
        .collect();
    assert_eq!(
        inputs,
        [
            ("toolchain", "string"),
            ("release", "bool"),
            ("features", "list(string)")
        ]
    );
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    };
    let vars = p.eval_vars(&ev).unwrap();
    let ctx = p.context(Some(build), &ev, &vars, Some(&HashMap::new()));
    let image = p.template(build.image.as_option(), &ctx).unwrap();
    assert_eq!(image, ("rust:1.82".to_string(), true));
    let features = p.template(build.env.get("FEATURES"), &ctx).unwrap();
    assert_eq!(features.0, "");
    let ctx = p.context(Some(publish), &ev, &vars, Some(&HashMap::new()));
    assert_eq!(
        p.condition(publish.condition.as_option(), &ctx).unwrap(),
        hod_pipeline::Tri::True
    );
}

#[test]
fn a_template_job_takes_the_callers_matrix() {
    let src = r#"version: 0
on: [push]
jobs:
  lint:
    uses: ./.hod/components/lint
    matrix: {os: [linux, macos]}
  after:
    needs: [lint]
    steps: [{run: x}]
"#;
    let p = compile(src, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["after", "lint/lint (linux)", "lint/lint (macos)"]);
    assert_eq!(
        job(&p, "lint/lint (linux)").matrix.as_option().unwrap().job,
        "lint/lint"
    );
    assert_eq!(job(&p, "after").needs, ["lint/lint"]);
}

#[test]
fn a_template_step_uses_a_component_granted_by_the_template() {
    let t = r#"name: t
secrets: [registry]
jobs:
  j:
    secrets: [registry]
    steps: [{uses: ./.hod/components/setup}]
"#;
    let src = r#"version: 0
on: [push]
jobs:
  x:
    uses: ./.hod/components/t
    secrets: {registry: ORG_REGISTRY}
"#;
    let p = compile(src, &files(&[(".hod/components/t/component.yaml", t)]))
        .unwrap_or_else(|d| panic!("{d}"));
    let g = &job(&p, "x/j").steps[0].secrets[0];
    assert_eq!(
        (g.name.as_str(), g.file.as_str()),
        ("ORG_REGISTRY", "registry")
    );
}

#[test]
fn a_template_grant_keeps_its_as_when_the_caller_maps_it() {
    let t = r#"name: t
secrets: [registry]
jobs:
  j:
    steps:
      - run: x
        secrets: [{name: registry, as: REGISTRY_TOKEN}]
"#;
    let src = r#"version: 0
on: [push]
jobs:
  x:
    uses: ./.hod/components/t
    secrets: {registry: ORG_REGISTRY}
"#;
    let p = compile(src, &files(&[(".hod/components/t/component.yaml", t)]))
        .unwrap_or_else(|d| panic!("{d}"));
    let g = &job(&p, "x/j").steps[0].secrets[0];
    assert_eq!(
        (g.name.as_str(), g.file.as_str()),
        ("ORG_REGISTRY", "REGISTRY_TOKEN")
    );
}

/// Each case: the pipeline's jobs, extra files, and substrings the
/// diagnostics must contain.
const ERROR_CASES: &[(&str, &str, &[File], &[&str])] = &[
    (
        "a key the caller can't set",
        "  x:\n    uses: ./.hod/components/lint\n    image: alpine\n    env: {A: b}\n",
        &[],
        &[
            "job x: image can't be set on a job that uses a template",
            "job x: env can't be set on a job that uses a template",
        ],
    ),
    (
        "an unknown input and a missing required one",
        "  x:\n    uses: ./.hod/components/req\n    with: {colour: red}\n",
        &[(
            ".hod/components/req/component.yaml",
            "name: req\ninputs: {color: string}\njobs:\n  j:\n    steps: [{run: x}]\n",
        )],
        &[
            r#"job x: with: ./.hod/components/req has no input "colour" (did you mean "color"?)"#,
            r#"missing input "color" (string)"#,
        ],
    ),
    (
        "an input of the wrong type",
        "  x:\n    uses: ./.hod/components/lint\n    with: {strict: '${{ event.branch }}'}\n",
        &[],
        &["job x: with: strict: the input is bool"],
    ),
    (
        "inputs outside a template",
        "  x:\n    env: {A: '${{ inputs.a }}'}\n    steps: [{run: x}]\n",
        &[],
        &["inputs.a: inputs.* exist only in a template's component.yaml"],
    ),
    (
        "the caller's steps reading the template's inputs",
        "  svc:\n    uses: ./.hod/components/rust-service\n    secrets: {registry: R}\n    with:\n      test: [{run: x, env: {A: '${{ inputs.toolchain }}'}}]\n",
        &[],
        &["the steps you give a template can't read its inputs"],
    ),
    (
        "an input the template doesn't have",
        "  x:\n    uses: ./.hod/components/typo\n",
        &[(
            ".hod/components/typo/component.yaml",
            "name: typo\ninputs: {strict: {type: bool, default: \"true\"}}\njobs:\n  j:\n    if: inputs.stric\n    steps: [{run: x}]\n",
        )],
        &[r#"inputs.stric: the template has no input "stric" (did you mean "inputs.strict"?)"#],
    ),
    (
        "an unmapped secret, and one the template doesn't take",
        "  svc:\n    uses: ./.hod/components/rust-service\n    secrets: {token: X}\n",
        &[],
        &[
            r#"job svc: secrets: ./.hod/components/rust-service has no secret "token""#,
            r#"needs its secret "registry" mapped to one of yours"#,
        ],
    ),
    (
        "secrets as a list",
        "  svc:\n    uses: ./.hod/components/rust-service\n    secrets: [registry]\n",
        &[],
        &["secrets: maps the template's names to yours, such as {registry: MY_SECRET}"],
    ),
    (
        "a grant the template doesn't declare",
        "  x:\n    uses: ./.hod/components/undeclared\n",
        &[(
            ".hod/components/undeclared/component.yaml",
            "name: u\njobs:\n  j:\n    steps: [{run: x, secrets: [OTHER]}]\n",
        )],
        &["secrets: OTHER isn't in the template's secrets:"],
    ),
    (
        "a template's job needing a job outside it",
        "  x:\n    uses: ./.hod/components/outside\n  other:\n    steps: [{run: x}]\n",
        &[(
            ".hod/components/outside/component.yaml",
            "name: o\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    needs: [other]\n    steps: [{run: x}]\n",
        )],
        &[r#"job x/b: needs "other", which isn't one of the template's jobs"#],
    ),
    (
        "nesting",
        "  x:\n    uses: ./.hod/components/nest\n",
        &[(
            ".hod/components/nest/component.yaml",
            "name: n\njobs:\n  j:\n    uses: ./.hod/components/lint\n    steps: [{run: x}]\n",
        )],
        &["job x/j: uses: a template's job can't use another template; templates don't nest"],
    ),
    (
        "a step component as a job's uses",
        "  x:\n    uses: ./.hod/components/setup\n",
        &[],
        &["job x: uses: ./.hod/components/setup is a step component"],
    ),
    (
        "a template as a step's uses",
        "  x:\n    steps: [{uses: ./.hod/components/lint}]\n",
        &[],
        &["job x: step 1: uses: ./.hod/components/lint is a template"],
    ),
    (
        "a matrix on both sides",
        "  x:\n    uses: ./.hod/components/m\n    matrix: {os: [a, b]}\n",
        &[(
            ".hod/components/m/component.yaml",
            "name: m\njobs:\n  j:\n    matrix: {v: [1, 2]}\n    steps: [{run: x}]\n",
        )],
        &["job x/j: matrix: the job that uses the template has a matrix:"],
    ),
    (
        "a step component's keys in a template",
        "  x:\n    uses: ./.hod/components/mixed\n",
        &[(
            ".hod/components/mixed/component.yaml",
            "name: m\nruns: job\njobs:\n  j:\n    steps: [{run: x}]\n",
        )],
        &["component: runs is for step components; a template"],
    ),
    (
        "a steps input in a step component",
        "  x:\n    steps: [{uses: ./.hod/components/stepin}]\n",
        &[
            (
                ".hod/components/stepin/component.yaml",
                "name: s\nruns: job\nentrypoint: run.sh\nshell: sh\ninputs: {more: steps}\n",
            ),
            (".hod/components/stepin/run.sh", "true\n"),
        ],
        &["inputs: more: steps inputs are for templates"],
    ),
    (
        "a placeholder outside a template",
        "  x:\n    steps: [{steps: '${{ inputs.test }}'}]\n",
        &[],
        &["job x: step 1: steps: places a template's steps input"],
    ),
    (
        "a placeholder for an input that isn't steps",
        "  x:\n    uses: ./.hod/components/badplace\n",
        &[(
            ".hod/components/badplace/component.yaml",
            "name: b\ninputs: {more: {type: steps, default: []}}\njobs:\n  j:\n    steps:\n      - run: x\n      - steps: ${{ inputs.mroe }}\n",
        )],
        &[
            r#"job x/j: steps: "mroe" isn't one of the template's steps inputs (did you mean "more"?)"#,
        ],
    ),
    (
        "an input in runs-on",
        "  x:\n    uses: ./.hod/components/ro\n    matrix: {os: [a]}\n    with: {pool: big}\n",
        &[(
            ".hod/components/ro/component.yaml",
            "name: r\ninputs: {pool: string}\njobs:\n  j:\n    runs-on: '${{ inputs.pool }}'\n    steps: [{run: x}]\n",
        )],
        &["runs-on is resolved when the pipeline compiles"],
    ),
];

#[test]
fn template_errors() {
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

#[test]
fn diagnostics_point_at_the_templates_file() {
    let bad = "name: b\njobs:\n  j:\n    if: event.nope\n    steps: [{run: x}]\n";
    let src = "version: 0\non: [push]\njobs:\n  x:\n    uses: ./.hod/components/bad\n";
    let Err(err) = compile(src, &files(&[(".hod/components/bad/component.yaml", bad)])) else {
        panic!("compiled");
    };
    assert!(
        err.contains(".hod/components/bad/component.yaml:4:"),
        "the error names the template's file and line:\n{err}"
    );
}

#[test]
fn the_plan_shows_where_jobs_come_from() {
    let p = compile(PIPELINE, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let ev = ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        r#ref: "refs/heads/main".into(),
        ..Default::default()
    };
    let mut plan = hod_pipeline::plan::plan(&p, &ev).unwrap();
    let short = plan.to_string();
    assert!(
        short.contains("svc/build") && short.contains("from ./.hod/components/rust-service"),
        "{short}"
    );
    assert!(
        !short.contains("inputs:"),
        "inputs only with --expand:\n{short}"
    );
    plan.expand = true;
    let long = plan.to_string();
    assert!(
        long.contains("inputs: toolchain = 1.82, release = true, features = []"),
        "{long}"
    );
    assert!(long.contains("tests  (from the pipeline)"), "{long}");
    assert!(!long.contains("cargo build  (from the pipeline)"), "{long}");
}

const T_DIGEST: &str = "sha256:cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const S_DIGEST: &str = "sha256:dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

/// hod.lock with each (reference, digest).
fn lock(entries: &[(&str, &str)]) -> String {
    let mut l = hod_pipeline::lock::Lock::default();
    for (name, digest) in entries {
        l.components.insert(
            (*name).to_owned(),
            hod_pipeline::lock::Entry {
                version: "3.1.0".into(),
                repository: format!("ghcr.io/acme/{}", name.split('@').next().unwrap()),
                digest: (*digest).to_owned(),
                signer: "key:acme".into(),
                ..Default::default()
            },
        );
    }
    l.to_yaml()
}

/// A published template whose step uses a published step component, both
/// fetched.
#[test]
fn a_published_template_compiles_from_the_lock() {
    let template = "name: svc\njobs:\n  build:\n    steps:\n      - uses: hod/tool@v1\n";
    let tool = "name: tool\nruns: job\nentrypoint: run.sh\nshell: sh\n";
    let mut p = hod_pipeline::Published::default();
    let tdir = hod_pipeline::Published::dir(T_DIGEST);
    p.files
        .insert(&format!("{tdir}/component.yaml"), template, false);
    let s = hod_pipeline::Published::dir(S_DIGEST);
    p.files.insert(&format!("{s}/component.yaml"), tool, false);
    p.files.insert(&format!("{s}/run.sh"), "true\n", false);
    let mut f = files(&[]);
    f.insert(
        "hod.lock",
        lock(&[("acme/svc@v3", T_DIGEST), ("hod/tool@v1", S_DIGEST)]),
        false,
    );
    let src = "version: 0\non: [push]\njobs:\n  svc:\n    uses: acme/svc@v3\n";
    // The template's own refs come from its component.yaml.
    assert_eq!(hod_pipeline::published_refs(src), ["acme/svc@v3"]);
    assert_eq!(hod_pipeline::published_refs(template), ["hod/tool@v1"]);
    let pl =
        hod_pipeline::compile_with_published(".hod/pipeline.yaml", src, &f, &p, &mut checker())
            .unwrap_or_else(|d| panic!("{d}"));
    let j = job(&pl, "svc/build");
    let t = j.template.as_option().unwrap();
    assert_eq!(t.origin, "acme/svc@v3");
    assert_eq!(t.published.as_option().unwrap().digest, T_DIGEST);
    let c = j.steps[0].component.as_option().unwrap();
    assert_eq!(c.published.as_option().unwrap().digest, S_DIGEST);
    let plan = hod_pipeline::plan::plan(
        &pl,
        &ir::Event {
            r#type: "push".into(),
            branch: "main".into(),
            r#ref: "refs/heads/main".into(),
            ..Default::default()
        },
    )
    .unwrap()
    .to_string();
    assert!(plan.contains("from acme/svc@v3 = 3.1.0"), "{plan}");

    // Its steps can't use ./ components: those are the caller's paths.
    let local = "name: svc\njobs:\n  build:\n    steps:\n      - uses: ./.hod/components/setup\n";
    let mut p2 = hod_pipeline::Published::default();
    p2.files
        .insert(&format!("{tdir}/component.yaml"), local, false);
    let mut f = files(&[]);
    f.insert("hod.lock", lock(&[("acme/svc@v3", T_DIGEST)]), false);
    let Err(e) =
        hod_pipeline::compile_with_published(".hod/pipeline.yaml", src, &f, &p2, &mut checker())
    else {
        panic!("compiled");
    };
    let e = e.to_string();
    assert!(
        e.contains("a published template's steps can't use ./ components"),
        "{e}"
    );
    assert!(e.contains("acme/svc@v3 (component.yaml)"), "{e}");
}

/// The components a local template's steps use count as the pipeline's,
/// for the lock and for fetching.
#[test]
fn a_local_templates_published_components_are_the_pipelines() {
    let t =
        "name: t\njobs:\n  j:\n    steps: [{uses: hod/tool@v1}, {uses: ./.hod/components/setup}]\n";
    let f = files(&[(".hod/components/t/component.yaml", t)]);
    let src = "version: 0\non: [push]\njobs:\n  x:\n    uses: ./.hod/components/t\n  y:\n    steps: [{uses: hod/other@v2}]\n";
    assert_eq!(
        hod_pipeline::published_refs_with(src, &f),
        ["hod/other@v2", "hod/tool@v1"]
    );
    assert_eq!(hod_pipeline::component_refs(src), [".hod/components/t"]);
}

/// docs/examples/templates/rust-service compiles as a pipeline would use
/// it, with its default test steps and with the caller's.
#[test]
fn the_example_template_compiles() {
    let path = format!(
        "{}/../../docs/examples/templates/rust-service/component.yaml",
        env!("CARGO_MANIFEST_DIR")
    );
    let t = std::fs::read_to_string(&path).unwrap();
    let mut f = MapFiles::default();
    f.insert(".hod/components/rust-service/component.yaml", t, false);
    for with in [
        "",
        "\n    with: {toolchain: \"1.91\", test: [{run: cargo test --all}]}",
    ] {
        let src = format!(
            "version: 0\non: [push]\njobs:\n  svc:\n    uses: ./.hod/components/rust-service{with}\n    secrets: {{registry: CRATES_TOKEN}}\n"
        );
        let p = compile(&src, &f).unwrap_or_else(|d| panic!("{d}"));
        let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
        assert_eq!(names, ["svc/build", "svc/publish"]);
        // A steps input's default is the template's: in its file. The
        // caller's steps are in the pipeline's.
        let test = &job(&p, "svc/build").steps[1];
        let file = &test.location.as_option().unwrap().file;
        if with.is_empty() {
            assert_eq!(test.run, "cargo test --locked");
            assert_eq!(file, ".hod/components/rust-service/component.yaml");
        } else {
            assert_eq!(file, "");
        }
    }
}

#[test]
fn outputs_read_through_with_and_template_inputs_are_sent() {
    const TOOL: &str =
        "name: tool\nruns: job\nentrypoint: t.sh\nshell: sh\ninputs: {tag: {type: string}}\n";
    let src = r#"version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: x
        outputs: {tag: string, strict: bool, unread: string}
  deploy:
    needs: [plan]
    steps:
      - uses: ./.hod/components/tool
        with: {tag: '${{ jobs.plan.outputs.tag }}'}
  lint:
    uses: ./.hod/components/lint
    needs: [plan]
    with: {strict: '${{ jobs.plan.outputs.strict }}'}
"#;
    let f = files(&[
        (".hod/components/tool/component.yaml", TOOL),
        (".hod/components/tool/t.sh", "true\n"),
    ]);
    let p = compile(src, &f).unwrap_or_else(|d| panic!("{d}"));
    let read = |n: &str| p.outputs_read(job(&p, n));
    assert_eq!(read("deploy"), [("plan".to_string(), "tag".to_string())]);
    assert_eq!(
        read("lint/lint"),
        [("plan".to_string(), "strict".to_string())]
    );
}

/// A template whose inputs are partly known when the run is planned:
/// `version` and `count` read a need's outputs, `env` doesn't.
const DEPLOYER: &str = r#"name: deployer
inputs:
  env: {type: string}
  version: {type: string}
  count: {type: int}
jobs:
  deploy:
    concurrency: {group: 'deploy-${{ inputs.env }}'}
    if: jobs.plan.result == "success" || inputs.count > 0
    env: {V: '${{ inputs.version }}'}
    steps: [{run: x}]
"#;

const DEPLOYS: &str = r#"version: 0
on: [push]
jobs:
  plan:
    steps:
      - run: x
        outputs: {v: string, count: int}
  prod:
    uses: ./.hod/components/deployer
    needs: [plan]
    with: {env: prod, version: '${{ jobs.plan.outputs.v }}', count: '${{ jobs.plan.outputs.count }}'}
  staging:
    uses: ./.hod/components/deployer
    needs: [plan]
    with: {env: staging, version: '${{ jobs.plan.outputs.v }}', count: '${{ jobs.plan.outputs.count }}'}
"#;

fn deploys() -> Pipeline {
    let f = files(&[(".hod/components/deployer/component.yaml", DEPLOYER)]);
    compile(DEPLOYS, &f).unwrap_or_else(|d| panic!("{d}"))
}

fn push_main() -> ir::Event {
    ir::Event {
        r#type: "push".into(),
        branch: "main".into(),
        ..Default::default()
    }
}

#[test]
fn an_input_not_known_yet_leaves_the_others_known() {
    let p = deploys();
    let ev = push_main();
    let vars = p.eval_vars(&ev).unwrap();
    let group = |n: &str| p.job_group(job(&p, n), &ev, &vars).unwrap().unwrap().name;
    assert_eq!(group("prod/deploy"), "deploy-prod");
    assert_eq!(group("staging/deploy"), "deploy-staging");
    // What reads the unknown input waits for it.
    let ctx = p.context(Some(job(&p, "prod/deploy")), &ev, &vars, None);
    let env = &job(&p, "prod/deploy").env;
    assert!(!p.template(env.get("V"), &ctx).unwrap().1);
}

#[test]
fn an_input_that_fails_fails_the_job_instead_of_skipping_it() {
    use hod_pipeline::{Decision, decide_job};
    let p = deploys();
    let ev = push_main();
    let vars = p.eval_vars(&ev).unwrap();
    // plan failed, so it has no outputs: `count` can't be read, and the
    // `if:` that reads it is an error, not false.
    let failed = HashMap::from([(
        "plan".to_string(),
        ir::JobResult {
            result: "failure".into(),
            ..Default::default()
        },
    )]);
    match decide_job(&p, job(&p, "prod/deploy"), &ev, &vars, &failed) {
        Decision::Fail(r) => assert!(
            r.contains("inputs.count") && r.contains("plan ended with failure"),
            "{r}"
        ),
        d => panic!("{d:?}"),
    }
}

/// A template's job reads a sibling's outputs by its short name, whatever
/// the caller's key; the stored expression names the full one.
#[test]
fn a_template_job_reads_a_siblings_outputs() {
    let t = r#"name: t
jobs:
  build:
    steps:
      - run: x
        outputs: {version: string}
  publish:
    needs: [build]
    if: jobs.build.outputs.version != ""
    env: {V: '${{ jobs["build"].outputs.version }}'}
    steps: [{run: x}]
"#;
    let src = "version: 0\non: [push]\njobs:\n  a:\n    uses: ./.hod/components/t\n  b:\n    uses: ./.hod/components/t\n";
    let p = compile(src, &files(&[(".hod/components/t/component.yaml", t)]))
        .unwrap_or_else(|d| panic!("{d}"));
    for key in ["a", "b"] {
        let publish = job(&p, &format!("{key}/publish"));
        assert_eq!(
            publish.condition.as_option().unwrap().source,
            format!(r#"jobs["{key}/build"].outputs.version != """#)
        );
        assert_eq!(
            p.outputs_read(publish),
            [(format!("{key}/build"), "version".to_string())]
        );
    }
}
