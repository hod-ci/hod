//! Planner tests, ported from the Go prototype (1ebe3ee).

use std::collections::HashMap;

use buffa::MessageField;
use hod_cel::Checker;
use hod_pipeline::plan::{Plan, Status, plan};
use hod_pipeline::{Pipeline, compile, ir};

fn checker() -> Checker {
    Checker::new(hod_proto::DESCRIPTOR_SET).expect("checker")
}

fn hod_pipeline() -> Pipeline {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.hod/pipeline.yaml"
    ))
    .unwrap();
    // Its local components come from the repository.
    let files = hod_pipeline::FsFiles::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    hod_pipeline::compile_with_files(".hod/pipeline.yaml", &src, &files, &mut checker())
        .unwrap_or_else(|d| panic!("{d}"))
}

fn statuses(p: &Plan) -> HashMap<String, Status> {
    let mut m = HashMap::new();
    for j in &p.jobs {
        m.insert(j.name.clone(), j.status);
        for s in &j.steps {
            m.insert(format!("{}/{}", j.name, s.name), s.status);
        }
    }
    m
}

/// `ev` with the fields Hod works out, as the server and the CLI fill them.
fn derived(mut ev: ir::Event) -> ir::Event {
    hod_pipeline::event::derive(&mut ev);
    ev
}

fn push(branch: &str) -> ir::Event {
    derived(ir::Event {
        r#type: "push".into(),
        branch: branch.into(),
        r#ref: format!("refs/heads/{branch}"),
        sha: "abcdef0123".into(),
        ..Default::default()
    })
}

fn tag(name: &str) -> ir::Event {
    derived(ir::Event {
        r#type: "tag".into(),
        tag: name.into(),
        r#ref: format!("refs/tags/{name}"),
        sha: "abcdef0123".into(),
        ..Default::default()
    })
}

fn pull_request(changed: &[&str]) -> ir::Event {
    derived(ir::Event {
        r#type: "pull_request".into(),
        r#ref: "refs/pull/7/head".into(),
        sha: "abcdef0123".into(),
        changed_files: changed.iter().map(|f| f.to_string()).collect(),
        pull_request: MessageField::some(ir::PullRequest {
            number: 7,
            base_branch: "main".into(),
            ..Default::default()
        }),
        ..Default::default()
    })
}

#[test]
fn plans_hods_own_pipeline() {
    use Status::*;
    let p = hod_pipeline();
    // (name, event, triggered, expected statuses)
    type Case<'a> = (&'a str, ir::Event, bool, Vec<(&'a str, Status)>);
    let cases: Vec<Case> = vec![
        (
            "push to main",
            push("main"),
            true,
            vec![
                ("protos", Run),
                ("protos/buf breaking", Skip),
                ("test", Run),
                ("build", Run),
                ("dist", Skip),
            ],
        ),
        ("push to other branch", push("feature"), false, vec![]),
        (
            "pull request changing protos",
            pull_request(&["proto/hod/v1/event.proto"]),
            true,
            vec![
                ("protos/buf breaking", Run),
                ("protos/REST API breaking changes", Skip),
                ("dist", Skip),
            ],
        ),
        (
            "pull request changing docs",
            pull_request(&["docs/getting-started.md"]),
            true,
            vec![
                ("protos/buf breaking", Skip),
                ("protos/REST API breaking changes", Skip),
            ],
        ),
        (
            "release tag",
            tag("v1.0.0"),
            true,
            vec![("build", Run), ("dist", Run)],
        ),
        (
            "release candidate tag",
            tag("v1.0.0-rc.1"),
            true,
            vec![("build", Run), ("dist", Skip)],
        ),
        ("tag not matching", tag("nightly"), false, vec![]),
    ];
    for (name, ev, triggered, want) in cases {
        let r = plan(&p, &ev).unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(r.triggered, triggered, "{name}: {}", r.trigger_reason);
        let got = statuses(&r);
        for (k, s) in want {
            assert_eq!(got.get(k), Some(&s), "{name}: {k}\n{r}");
        }
    }
}

#[test]
fn release_tag_renders_vars() {
    let r = plan(&hod_pipeline(), &tag("v1.0.0")).unwrap();
    assert!(
        r.vars
            .contains(&("version".to_string(), "\"1.0.0\"".to_string())),
        "{:?}",
        r.vars
    );
    // The release job runs. Columns are aligned to the longest job name,
    // which Hod's own jobs change: compare without the spacing.
    let out = r.to_string();
    let words: Vec<String> = out
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    assert!(
        words
            .iter()
            .any(|l| l.starts_with("✓ dist needs celcheck, licenses, lint, test; image rust:1.99")),
        "{out}"
    );
}

#[test]
fn versions_of_release_candidates_and_branches() {
    let version = |ev: &ir::Event| {
        let r = plan(&hod_pipeline(), ev).unwrap();
        r.vars
            .iter()
            .find(|(k, _)| k == "version")
            .map(|(_, v)| v.clone())
    };
    assert_eq!(
        version(&tag("v1.0.0-rc.1")).as_deref(),
        Some("\"1.0.0-rc.1\"")
    );
    assert_eq!(version(&push("main")).as_deref(), Some("\"0.0.0-abcdef0\""));
}

#[test]
fn conditions_on_job_results_wait_for_the_run() {
    use Status::*;
    let src = "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  notify:\n    needs: [build]\n    if: jobs.build.result == \"failure\"\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let r = plan(&p, &push("main")).unwrap();
    assert_eq!(statuses(&r).get("notify"), Some(&Runtime), "{r}");
    let out = r.to_string();
    assert!(
        out.contains(
            "? notify  needs build; if: jobs.build.result == \"failure\" depends on job results"
        ),
        "{out}"
    );
}

#[test]
fn skip_propagates_through_needs() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    if: \"false\"\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let out = plan(&p, &push("main")).unwrap().to_string();
    assert!(
        out.contains("✗ b  needs a; needs a, which is skipped"),
        "unexpected plan:\n{out}"
    );
}

#[test]
fn a_job_reading_a_skipped_needs_result_is_not_skipped_with_it() {
    use Status::*;
    let src = "version: 0\non: [push]\njobs:\n  deploy:\n    if: \"false\"\n    steps: [{run: x}]\n  notify:\n    needs: [deploy]\n    if: jobs.deploy.result == \"skipped\"\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let r = plan(&p, &push("main")).unwrap();
    // A run evaluates notify's `if:`, which is then true.
    assert_eq!(statuses(&r).get("notify"), Some(&Runtime), "{r}");
}

#[test]
fn evaluation_errors_name_the_expression() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    if: event.pull_request.draft\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let err = plan(&p, &push("main")).unwrap_err().to_string();
    assert!(
        err.starts_with("job a: if: \"event.pull_request.draft\": field 'pull_request' is not set"),
        "{err}"
    );
}

#[test]
fn manual_runs_ignore_on_filters() {
    // Hod's own pipeline only runs on pushes to main, but a manual run of
    // any branch is planned.
    let p = hod_pipeline();
    let ev = ir::Event {
        r#type: "manual".into(),
        branch: "feature".into(),
        r#ref: "refs/heads/feature".into(),
        sha: "abcdef0123".into(),
        ..Default::default()
    };
    let plan = plan(&p, &ev).unwrap();
    assert!(plan.triggered, "{}", plan.trigger_reason);
    assert_eq!(plan.trigger_reason, "manual runs are always allowed");
    assert_eq!(statuses(&plan)["lint"], Status::Run);
}

#[test]
fn scheduled_runs_fire_without_on_and_see_their_name() {
    // Schedules live on the server (ADR-0017): every pipeline runs on them,
    // and jobs pick theirs with event.name.
    let src = r#"
version: 0
on: [push]
jobs:
  nightly:
    if: event.type == "schedule" && event.name == "nightly"
    steps: [{run: x}]
  always:
    steps: [{run: x}]
"#;
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let ev = |name: &str| ir::Event {
        r#type: "schedule".into(),
        name: name.into(),
        branch: "main".into(),
        r#ref: "refs/heads/main".into(),
        sha: "abcdef0123".into(),
        ..Default::default()
    };
    let nightly = plan(&p, &ev("nightly")).unwrap();
    assert!(nightly.triggered, "{}", nightly.trigger_reason);
    assert_eq!(nightly.trigger_reason, "scheduled runs are always allowed");
    assert_eq!(statuses(&nightly)["nightly"], Status::Run);
    let hourly = plan(&p, &ev("hourly")).unwrap();
    assert_ne!(statuses(&hourly)["nightly"], Status::Run);
    assert_eq!(statuses(&hourly)["always"], Status::Run);
}

fn results(rs: &[(&str, &str)]) -> HashMap<String, ir::JobResult> {
    rs.iter()
        .map(|(n, r)| {
            (
                n.to_string(),
                ir::JobResult {
                    result: r.to_string(),
                    ..Default::default()
                },
            )
        })
        .collect()
}

#[test]
fn decide_job_follows_needs_and_if() {
    use hod_pipeline::{Decision, Skip, decide_job};
    let src = "version: 0\non: [push]\njobs:
  a:
    steps: [{run: x}]
  b:
    needs: [a]
    steps: [{run: x}]
  cleanup:
    needs: [a]
    if: jobs.a.result == \"failure\"
    steps: [{run: x}]
  never:
    if: event.branch == \"nope\"
    steps: [{run: x}]
  broken:
    if: event.pull_request.draft
    steps: [{run: x}]
";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let ev = push("main");
    let vars = p.eval_vars(&ev).unwrap();
    let job = |n: &str| p.ir.jobs.iter().find(|j| j.name == n).unwrap();
    let decide = |n: &str, rs: &[(&str, &str)]| decide_job(&p, job(n), &ev, &vars, &results(rs));

    assert_eq!(decide("a", &[]), Decision::Run);
    assert_eq!(decide("b", &[("a", "success")]), Decision::Run);
    assert_eq!(
        decide("b", &[("a", "failure")]),
        Decision::Skip(Skip::Dependency, "needs a, which ended with failure".into())
    );
    // An if: that reads jobs.* decides for itself.
    assert_eq!(decide("cleanup", &[("a", "failure")]), Decision::Run);
    assert!(matches!(
        decide("cleanup", &[("a", "success")]),
        Decision::Skip(..)
    ));
    assert_eq!(
        decide("never", &[]),
        Decision::Skip(
            Skip::Condition,
            "if: event.branch == \"nope\" is false".into()
        )
    );
    assert!(matches!(decide("broken", &[]), Decision::Fail(r) if r.starts_with("if: ")));
}

fn output(ty: &str, raw: &str) -> ir::OutputValue {
    hod_pipeline::outputs::parse(ty, raw.as_bytes()).unwrap()
}

/// A result with outputs.
fn with_outputs(result: &str, outputs: &[(&str, ir::OutputValue)]) -> ir::JobResult {
    let mut r = ir::JobResult {
        result: result.into(),
        ..Default::default()
    };
    for (n, v) in outputs {
        r.outputs.insert((*n).to_string(), v.clone());
    }
    r
}

#[test]
fn outputs_reach_the_jobs_that_need_them() {
    use hod_pipeline::{Decision, Skip, decide_job};
    let src = "version: 0\non: [push]\njobs:
  plan:
    steps:
      - run: x
        outputs: {version: string, publish: bool, targets: list(string), n: int}
  release:
    needs: [plan]
    if: jobs.plan.outputs.publish && jobs.plan.outputs.n > 1
    env:
      V: ${{ jobs.plan.outputs.version }}
      T: ${{ jobs.plan.outputs.targets.join(\",\") }}
    steps: [{run: x}]
  report:
    needs: [plan]
    if: jobs.plan.result != \"cancelled\" && jobs.plan.outputs.publish
    steps: [{run: x}]
";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let ev = push("main");
    let vars = p.eval_vars(&ev).unwrap();
    let job = |n: &str| p.ir.jobs.iter().find(|j| j.name == n).unwrap();
    let plan_ok = with_outputs(
        "success",
        &[
            ("version", output("string", "1.2.0\n")),
            ("publish", output("bool", "true")),
            ("targets", output("list(string)", r#"["a","b"]"#)),
            ("n", output("int", "2")),
        ],
    );
    let results = HashMap::from([("plan".to_string(), plan_ok)]);
    assert_eq!(
        decide_job(&p, job("release"), &ev, &vars, &results),
        Decision::Run
    );
    let ctx = p.context(Some(job("release")), &ev, &vars, Some(&results));
    let env = &job("release").env;
    let render = |k: &str| p.template(env.get(k), &ctx).unwrap().0;
    assert_eq!((render("V"), render("T")), ("1.2.0".into(), "a,b".into()));

    // A job that didn't succeed has no outputs. A job that reads only
    // outputs is skipped, as on GitHub; one that also reads the result
    // decides itself, and reading a missing output is an error that says
    // why.
    let failed = HashMap::from([("plan".to_string(), with_outputs("failure", &[]))]);
    assert_eq!(
        decide_job(&p, job("release"), &ev, &vars, &failed),
        Decision::Skip(
            Skip::Dependency,
            "needs plan, which ended with failure".into()
        )
    );
    match decide_job(&p, job("report"), &ev, &vars, &failed) {
        Decision::Fail(r) => assert!(
            r.contains(
                "jobs.plan.outputs.publish: plan ended with failure, so it has no outputs; read it only after checking jobs.plan.result == \"success\""
            ),
            "{r}"
        ),
        d => panic!("{d:?}"),
    }
    // A job that succeeded without writing an output: why it's missing.
    let succeeded = HashMap::from([("plan".to_string(), with_outputs("success", &[]))]);
    match decide_job(&p, job("report"), &ev, &vars, &succeeded) {
        Decision::Fail(r) => assert!(
            r.contains(
                "jobs.plan.outputs.publish: plan has no value for it (the step that writes it was skipped by its `if:`, or failed and allow_failure let it through)"
            ),
            "{r}"
        ),
        d => panic!("{d:?}"),
    }
}

#[test]
fn matrix_instances_must_agree_on_the_outputs_read() {
    use hod_pipeline::{Decision, decide_job};
    let src = "version: 0\non: [push]\njobs:
  build:
    matrix: {os: [x, y]}
    steps:
      - run: x
        outputs: {version: string, digest: string}
  release:
    needs: [build]
    env: {V: '${{ jobs.build.outputs.version }}'}
    steps: [{run: x}]
  other:
    needs: [build]
    steps: [{run: x}]
";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let ev = push("main");
    let vars = p.eval_vars(&ev).unwrap();
    let job = |n: &str| p.ir.jobs.iter().find(|j| j.name == n).unwrap();
    let inst = |version: &str, digest: &str| {
        with_outputs(
            "success",
            &[
                ("version", output("string", version)),
                ("digest", output("string", digest)),
            ],
        )
    };
    let same = HashMap::from([
        ("build (x)".to_string(), inst("1.0", "aa")),
        ("build (y)".to_string(), inst("1.0", "bb")),
    ]);
    // The digests differ, but release only reads the version.
    assert_eq!(
        decide_job(&p, job("release"), &ev, &vars, &same),
        Decision::Run
    );
    let ctx = p.context(Some(job("release")), &ev, &vars, Some(&same));
    assert_eq!(
        p.template(job("release").env.get("V"), &ctx).unwrap().0,
        "1.0"
    );

    let differ = HashMap::from([
        ("build (x)".to_string(), inst("1.0", "aa")),
        ("build (y)".to_string(), inst("1.1", "aa")),
    ]);
    assert_eq!(
        decide_job(&p, job("release"), &ev, &vars, &differ),
        Decision::Conflict(
            "build (x) and build (y) wrote different values for output \"version\" (\"1.0\" and \"1.1\"), which release reads".into()
        )
    );
    assert_eq!(
        decide_job(&p, job("other"), &ev, &vars, &differ),
        Decision::Run
    );
}

#[test]
fn plans_matrix_instances() {
    let src = "version: 0\non: [push]\njobs:\n  test:\n    matrix: {os: [linux, macos], go: ['1.9', '1.10']}\n    fail_fast: true\n    max_parallel: 2\n    if: matrix.os == \"linux\"\n    image: 'golang:${{ matrix.go }}'\n    steps: [{run: x}]\n  release:\n    needs: [test]\n    steps: [{run: x}]\n  docs:\n    if: \"false\"\n    matrix: {lang: [en, fr]}\n    steps: [{run: x}]\n  publish:\n    needs: [docs]\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let out = plan(&p, &push("main")).unwrap();
    let names: Vec<&str> = out.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "docs (en)",
            "docs (fr)",
            "test (linux, 1.9)",
            "test (linux, 1.10)",
            "test (macos, 1.9)",
            "test (macos, 1.10)",
            "publish",
            "release",
        ]
    );
    let st = statuses(&out);
    assert_eq!(st["test (linux, 1.10)"], Status::Run);
    assert_eq!(st["test (macos, 1.9)"], Status::Skip);
    assert_eq!(st["release"], Status::Run, "some instances run");
    assert_eq!(st["publish"], Status::Skip, "every instance is skipped");
    let text = out.to_string();
    assert!(
        text.contains("✓ test (linux, 1.10)  image golang:1.10; fail_fast; max_parallel 2"),
        "unexpected plan:\n{text}"
    );
    assert!(
        text.contains("publish             needs docs; needs docs, which is skipped"),
        "unexpected plan:\n{text}"
    );
}

#[test]
fn plans_concurrency_groups() {
    let src = "version: 0\non: [push, pull_request]\nconcurrency: {group: 'ci-${{ event.branch }}', policy: cancel_other}\njobs:\n  deploy:\n    matrix: {env: [prod]}\n    concurrency: {group: 'deploy-${{ matrix.env }}'}\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let text = plan(&p, &push("main")).unwrap().to_string();
    assert!(
        text.contains("group:   ci-main (cancel_other)\n"),
        "unexpected plan:\n{text}"
    );
    assert!(
        text.contains("✓ deploy (prod)  group deploy-prod (buffer_all)"),
        "unexpected plan:\n{text}"
    );

    let src = "version: 0\non: [pull_request]\njobs:\n  a:\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let mut ev = push("feature");
    ev.r#type = "pull_request".into();
    ev.pull_request = buffa::MessageField::some(hod_pipeline::ir::PullRequest {
        number: 7,
        base_branch: "main".into(),
        ..Default::default()
    });
    ev.repository = buffa::MessageField::some(hod_pipeline::ir::Repository {
        full_name: "acme/web".into(),
        ..Default::default()
    });
    let text = plan(&p, &ev).unwrap().to_string();
    assert!(
        text.contains("group:   pr:web:7 (cancel_other, built in for pull requests)"),
        "unexpected plan:\n{text}"
    );
}

#[test]
fn plans_timeouts_retries_and_allowed_failures() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    timeout: 1h30m\n    retry: 2\n    allow_failure: true\n    steps:\n      - run: x\n        timeout: 90s\n        allow_failure: {exit_codes: [1, 2]}\n  b:\n    retry: [{exit_codes: [137]}, {when: timeout, max: 1}]\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let text = plan(&p, &push("main")).unwrap().to_string();
    assert!(
        text.contains("✓ a  timeout 1h30m; retry 2; allow_failure\n      ✓ x  (timeout 1m30s)  (allow_failure 1, 2)"),
        "unexpected plan:\n{text}"
    );
    assert!(
        text.contains("✓ b  retry (2 rules)"),
        "unexpected plan:\n{text}"
    );
}

#[test]
fn plans_show_services_with_rendered_images() {
    let src = "version: 0\non: [push]\njobs:\n  t:\n    matrix: {pg: ['17']}\n    services:\n      postgres: 'postgres:${{ matrix.pg }}'\n      redis: redis:7\n    steps: [{run: x}]\n";
    let p = compile("p.yaml", src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let pl = plan(&p, &push("main")).unwrap();
    assert_eq!(
        pl.jobs[0].services,
        [
            ("postgres".to_string(), "postgres:17".to_string()),
            ("redis".to_string(), "redis:7".to_string())
        ]
    );
    assert!(
        pl.to_string()
            .contains("services postgres (postgres:17), redis (redis:7)")
    );
}

#[test]
fn step_expressions_wait_for_the_steps_they_read() {
    let p = Pipeline::from_ir(ir::Pipeline::default());
    let ctx = p.context(
        None,
        &push("main"),
        &hod_pipeline::VarValues::default(),
        None,
    );
    let found = ir::Expr {
        source: r#"steps.scan.result == "success" && steps.scan.outputs.found"#.into(),
        ..Default::default()
    };
    // Before the job runs, nothing is known about its steps.
    assert_eq!(
        p.condition(Some(&found), &ctx),
        Ok(hod_pipeline::Tri::Unknown)
    );
    let eval = p.step_eval(ctx);
    assert_eq!(
        eval.condition_now(Some(&found)),
        Ok(hod_pipeline::Tri::Unknown)
    );
    // Once the step ran, its result and outputs are.
    let mut steps = std::collections::BTreeMap::new();
    steps.insert(
        "scan".to_string(),
        hod_pipeline::StepState {
            result: "success".into(),
            outputs: [("found".to_string(), output("bool", "true"))].into(),
        },
    );
    assert_eq!(
        eval.condition(Some(&found), &steps),
        Ok(hod_pipeline::Tri::True)
    );
    steps.get_mut("scan").unwrap().result = "failure".into();
    assert_eq!(
        eval.condition(Some(&found), &steps),
        Ok(hod_pipeline::Tri::False)
    );
}
