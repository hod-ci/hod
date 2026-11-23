//! Compiler tests, ported from the Go prototype (1ebe3ee) plus checks the Go
//! version didn't have.

use kiln_cel::Checker;
use kiln_pipeline::{Diagnostics, Pipeline, Tri, compile, ir};

fn checker() -> Checker {
    Checker::new(kiln_proto::DESCRIPTOR_SET).expect("checker")
}

fn compile_src(src: &str) -> Result<Pipeline, Diagnostics> {
    compile("p.yaml", src, &mut checker())
}

#[test]
fn compiles_kilns_own_pipeline() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.kiln/pipeline.yaml"
    ))
    .unwrap();
    let p = compile(".kiln/pipeline.yaml", &src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let jobs: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(
        jobs,
        ["build", "celcheck", "dist", "lint", "protos", "test"],
        "sorted by name"
    );
    let vars: Vec<&str> = p.ir.vars.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(vars, ["is_release", "protos_changed", "version"]);
    assert_eq!(p.ir.vars[2].expr.as_option().unwrap().result_type, "string");
    assert_eq!(p.ir.source_path, ".kiln/pipeline.yaml");

    let mut ev = ir::Event {
        r#type: "tag".into(),
        tag: "v1.2.0".into(),
        r#ref: "refs/tags/v1.2.0".into(),
        sha: "abcdef0123".into(),
        ..Default::default()
    };
    kiln_pipeline::event::derive(&mut ev);
    let vars = p.eval_vars(&ev).unwrap();
    assert_eq!(kiln_cel::display(vars.get("version").unwrap()), "\"1.2.0\"");
}

/// Each case: source, and substrings that must each appear in the diagnostics.
const ERROR_CASES: &[(&str, &str, &[&str])] = &[
    (
        "missing required keys",
        "on: [push]\n",
        &[
            r#"missing required key "version""#,
            r#"missing required key "jobs""#,
        ],
    ),
    (
        "wrong version",
        "version: 2\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n",
        &["1:10: version: only version 0 is supported"],
    ),
    (
        "unknown key with suggestion",
        "version: 0\non: [push]\njobs:\n  a:\n    need: [b]\n    steps: [{run: x}]\n",
        &[r#"5:5: job a: unknown key "need" (did you mean "needs"?)"#],
    ),
    (
        "docker not a boolean",
        "version: 0\non: [push]\njobs:\n  a:\n    docker: yes\n    steps: [{run: x}]\n",
        &["5:13: job a: docker must be true or false"],
    ),
    (
        "docker quoted",
        "version: 0\non: [push]\njobs:\n  a:\n    docker: \"true\"\n    steps: [{run: x}]\n",
        &["job a: docker must be true or false"],
    ),
    (
        "future key",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {go: [1]}\n    steps: [{run: x}]\n",
        &[r#"job a: "matrix" is not supported in v0 yet"#],
    ),
    (
        "future trigger",
        "version: 0\non:\n  schedule: {}\njobs:\n  a:\n    steps: [{run: x}]\n",
        &[r#"on: "schedule" is not supported in v0 yet"#],
    ),
    (
        "if must be bool",
        "version: 0\non: [push]\njobs:\n  a:\n    if: event.ref\n    steps: [{run: x}]\n",
        &[r#"job a: if: must be bool, but "event.ref" is string"#],
    ),
    (
        "undeclared field points at the column",
        "version: 0\non: [push]\njobs:\n  a:\n    if: event.reff == \"x\"\n    steps: [{run: x}]\n",
        &["5:14: job a: if:", "reff"],
    ),
    (
        "unknown var",
        "version: 0\non: [push]\njobs:\n  a:\n    if: vars.nope\n    steps: [{run: x}]\n",
        &[r#"job a: if: unknown var "vars.nope""#],
    ),
    (
        "unknown var with suggestion",
        "version: 0\non: [push]\nvars:\n  is_tag: 'true'\njobs:\n  a:\n    if: vars.is_tga\n    steps: [{run: x}]\n",
        &[r#"unknown var "vars.is_tga" (did you mean "vars.is_tag"?)"#],
    ),
    (
        "changed() takes literals",
        "version: 0\non: [push]\nvars:\n  dir: '\"docs\"'\njobs:\n  a:\n    if: changed(vars.dir)\n    steps: [{run: x}]\n",
        &["job a: if: changed() takes string literals"],
    ),
    (
        "changed() with a bad pattern",
        "version: 0\non: [push]\njobs:\n  a:\n    if: changed(\"[a-\")\n    steps: [{run: x}]\n",
        &[r#"job a: if: changed("[a-"): unclosed character class"#],
    ),
    (
        "changed() with a pattern that never matches",
        "version: 0\non: [push]\njobs:\n  a:\n    if: changed(\"../src\", \"/docs\", \"\", \"./ok\")\n    steps: [{run: x}]\n",
        &[
            r#"job a: if: changed("../src"): patterns are relative"#,
            r#"job a: if: changed("/docs"): patterns are relative"#,
            r#"job a: if: changed(""): patterns are relative"#,
        ],
    ),
    (
        "Kiln's own variables can't be set",
        "version: 0\non: [push]\njobs:\n  a:\n    env: {KILN_SHA: x, KILN_SERVER: x, CI: 'false'}\n    steps:\n      - run: x\n        env: {KILN: x}\n",
        &[
            "job a: env: KILN_SHA is set by Kiln and can't be changed",
            "env: KILN is set by Kiln",
        ],
    ),
    (
        "var cycle",
        "version: 0\non: [push]\nvars:\n  a: vars.b\n  b: vars.a\njobs:\n  x:\n    steps: [{run: x}]\n",
        &["vars: cycle: a -> b -> a"],
    ),
    (
        "needs unknown job",
        "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  test:\n    needs: [buld]\n    steps: [{run: x}]\n",
        &[r#"job test: needs unknown job "buld" (did you mean "build"?)"#],
    ),
    (
        "needs cycle",
        "version: 0\non: [push]\njobs:\n  a:\n    needs: [b]\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    steps: [{run: x}]\n",
        &["jobs: needs cycle: a -> b -> a"],
    ),
    (
        "expressions in run are rejected",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: echo ${{ event.sha }}\n",
        &["run must not contain ${{ }} expressions"],
    ),
    (
        "unclosed template",
        "version: 0\non: [push]\njobs:\n  a:\n    image: 'golang:${{ event.sha'\n    steps: [{run: x}]\n",
        &["job a: image: unclosed ${{"],
    ),
    (
        "template must be printable",
        "version: 0\non: [push]\njobs:\n  a:\n    image: 'x:${{ event.changed_files }}'\n    steps: [{run: x}]\n",
        &["only strings, numbers and booleans"],
    ),
    (
        "if does not take ${{ }}",
        "version: 0\non: [push]\njobs:\n  a:\n    if: ${{ true }}\n    steps: [{run: x}]\n",
        &["write the expression without ${{ }}"],
    ),
    (
        "step uses is future",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - uses: kiln/setup-go@v1\n",
        &[r#"step 1: "uses" is not supported in v0 yet"#],
    ),
    (
        "push needs full ref patterns",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        push: [v*, refs/**]\n",
        &[
            "must be a full ref name starting with refs/",
            "** isn't supported",
        ],
    ),
    (
        "push and cache don't mix",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        push: [refs/tags/*]\n        cache: {inputs: [a]}\n",
        &["a step that pushes has side effects, so it can't have cache:"],
    ),
    (
        "push needs a pattern",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        push: []\n",
        &["push needs at least one ref pattern"],
    ),
    (
        "duplicate key",
        "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  a:\n    steps: [{run: y}]\n",
        &[r#"6:3: jobs: duplicate key "a" (first defined at 4:3)"#],
    ),
    // Not in the Go prototype:
    (
        "jobs.* must be in needs",
        "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    if: jobs.a.result == 'success'\n    steps: [{run: x}]\n",
        &[r#"job b: if: jobs.a is only available to jobs that need "a"; add it to needs"#],
    ),
    (
        "unknown job in expression",
        "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  b:\n    needs: [build]\n    if: jobs.buidl.result == 'success'\n    steps: [{run: x}]\n",
        &[r#"unknown job "jobs.buidl" (did you mean "jobs.build"?)"#],
    ),
    (
        "vars can't read jobs",
        "version: 0\non: [push]\nvars:\n  ok: jobs.a.result == 'success'\njobs:\n  a:\n    steps: [{run: x}]\n",
        &["vars.ok: vars can't read jobs.a"],
    ),
    (
        "template error points at the column",
        "version: 0\non: [push]\njobs:\n  a:\n    image: 'img:${{ event.shaa }}'\n    steps: [{run: x}]\n",
        &["5:26: job a: image:", "shaa"],
    ),
    (
        "column counts characters, not bytes",
        "version: 0\non: [push]\njobs:\n  a:\n    env:\n      É: x\n    if: \"'é' == event.reff\"\n    steps: [{run: x}]\n",
        &["7:22: job a: if:", "is not a valid variable name"],
    ),
    (
        "too expensive",
        "version: 0\non: [push]\njobs:\n  a:\n    if: event.changed_files.all(x, event.changed_files.all(y, x + y != y + x))\n    steps: [{run: x}]\n",
        &["may be too expensive to evaluate"],
    ),
    (
        "empty value points at the key",
        "version: 0\non: [push]\njobs:\n  a:\n    if:\n    steps: [{run: x}]\n",
        &["5:5: job a: if must not be empty"],
    ),
    (
        "invalid YAML",
        "version: 0\non: [push\n",
        &["invalid YAML:"],
    ),
    (
        "merge keys",
        "version: 0\non: [push]\njobs:\n  a:\n    <<: {}\n    steps: [{run: x}]\n",
        &["YAML merge keys (<<) are not supported"],
    ),
    (
        "aliases",
        "version: 0\non: [push]\njobs:\n  a:\n    runs-on: &l linux\n    steps: [{run: x}]\n  b:\n    runs-on: *l\n    steps: [{run: x}]\n",
        &["YAML aliases are not supported"],
    ),
    (
        "unknown cache preset",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [rusty]\n    steps: [{run: x}]\n",
        &[
            r#"job a: cache: unknown preset "rusty" (did you mean "rust"?); built in: go, npm, pip, rust"#,
        ],
    ),
    (
        "cache not a list",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: rust\n    steps: [{run: x}]\n",
        &["job a: cache must be a list of presets (go, npm, pip, rust)"],
    ),
    (
        "cache without key files",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [{paths: [~/.m2]}]\n    steps: [{run: x}]\n",
        &["job a: cache: needs at least one entry in key_files"],
    ),
    (
        "cache paths a shell would run",
        "version: 0\non: [push]\njobs:\n  a:\n    cache:\n      - {paths: ['$(id)/x', ../up, /], key_files: [/etc/passwd]}\n    steps: [{run: x}]\n",
        &[
            r#"path "$(id)/x": $ must start $VAR or ${VAR}"#,
            r#"path "../up" has a .. segment"#,
            r#"path "/" is the whole root, home or workspace"#,
            r#"key file pattern "/etc/passwd" must be relative to the workspace"#,
        ],
    ),
    (
        "cache listed twice",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [go, go]\n    steps: [{run: x}]\n",
        &["job a: cache: the same entry is listed twice"],
    ),
];

#[test]
fn compile_errors() {
    let mut checker = checker();
    let mut failures = Vec::new();
    for (name, src, want) in ERROR_CASES {
        let got = match compile("p.yaml", src, &mut checker) {
            Ok(_) => String::from("<compiled without errors>"),
            Err(d) => d.to_string(),
        };
        for w in *want {
            if !got.contains(w) {
                failures.push(format!("{name}: missing {w:?} in:\n{got}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n\n"));
}

#[test]
fn condition_unknown_until_jobs_finish() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    if: jobs.a.result == \"success\"\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let cond = p.ir.jobs[1].condition.as_option();
    let ev = ir::Event::default();
    let vars = p.eval_vars(&ev).unwrap();
    assert_eq!(
        p.condition(cond, &p.context(&ev, &vars, None)).unwrap(),
        Tri::Unknown
    );
    let results = std::collections::HashMap::from([(
        "a".to_string(),
        ir::JobResult {
            result: "success".into(),
            ..Default::default()
        },
    )]);
    assert_eq!(
        p.condition(cond, &p.context(&ev, &vars, Some(&results)))
            .unwrap(),
        Tri::True
    );
}

#[test]
fn templates_render() {
    let src = "version: 0\non: [push]\nvars:\n  n: 'size(event.changed_files)'\njobs:\n  a:\n    image: 'img:${{ event.sha }}-${{ vars.n }}'\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let ev = ir::Event {
        sha: "abc".into(),
        changed_files: vec!["x".into(), "y".into()],
        ..Default::default()
    };
    let vars = p.eval_vars(&ev).unwrap();
    let (s, known) = p
        .template(p.ir.jobs[0].image.as_option(), &p.context(&ev, &vars, None))
        .unwrap();
    assert_eq!((s.as_str(), known), ("img:abc-2", true));
}

#[test]
fn push_grants_compile_to_ref_patterns() {
    let p = compile_src(
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        push: [refs/tags/v*, refs/heads/main]\n      - run: y\n",
    )
    .unwrap();
    let steps = &p.ir.jobs[0].steps;
    assert_eq!(steps[0].push, ["refs/tags/v*", "refs/heads/main"]);
    assert!(steps[1].push.is_empty());
}

#[test]
fn docker_flag() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    docker: true\n    steps: [{run: x}]\n  b:\n    docker: false\n    steps: [{run: x}]\n  c:\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let flags: Vec<_> =
        p.ir.jobs
            .iter()
            .map(|j| (j.name.as_str(), j.docker))
            .collect();
    assert_eq!(flags, [("a", true), ("b", false), ("c", false)]);
}

#[test]
fn job_caches_expand_presets_and_keep_inline_entries() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    cache:\n      - rust\n      - paths: [target, '${M2:-$HOME/.m2}']\n        key_files: ['**/pom.xml']\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let c = &p.ir.jobs[0].dependency_caches;
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].origin, "kiln/presets/cache/rust@builtin");
    assert_eq!(c[0].key_files, ["**/Cargo.lock"]);
    assert!(c[0].paths[0].starts_with("${CARGO_HOME:-$HOME/.cargo}/"));
    assert_eq!(c[1].origin, "");
    assert_eq!(c[1].paths, ["target", "${M2:-$HOME/.m2}"]);
}
