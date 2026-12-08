//! Compiler tests, ported from the Go prototype (1ebe3ee) plus checks the Go
//! version didn't have.

use hod_cel::Checker;
use hod_pipeline::{Diagnostics, Pipeline, Tri, compile, ir};

fn checker() -> Checker {
    Checker::new(hod_proto::DESCRIPTOR_SET).expect("checker")
}

fn compile_src(src: &str) -> Result<Pipeline, Diagnostics> {
    compile("p.yaml", src, &mut checker())
}

#[test]
fn compiles_hods_own_pipeline() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../.hod/pipeline.yaml"
    ))
    .unwrap();
    let files = hod_pipeline::FsFiles::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."));
    let p = hod_pipeline::compile_with_files(".hod/pipeline.yaml", &src, &files, &mut checker())
        .unwrap_or_else(|d| panic!("{d}"));
    let jobs: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    // Hod's own jobs come and go: they are sorted by name, and `test` is
    // one of them.
    let mut sorted = jobs.clone();
    sorted.sort_unstable();
    assert_eq!(jobs, sorted, "sorted by name");
    assert!(jobs.contains(&"test"), "{jobs:?}");
    let vars: Vec<&str> = p.ir.vars.iter().map(|v| v.name.as_str()).collect();
    // Hod's own vars come and go too; version is one of them.
    let version =
        p.ir.vars
            .iter()
            .find(|v| v.name == "version")
            .unwrap_or_else(|| panic!("no var version: {vars:?}"));
    assert_eq!(version.expr.as_option().unwrap().result_type, "string");
    assert_eq!(p.ir.source_path, ".hod/pipeline.yaml");

    let mut ev = ir::Event {
        r#type: "tag".into(),
        tag: "v1.2.0".into(),
        r#ref: "refs/tags/v1.2.0".into(),
        sha: "abcdef0123".into(),
        ..Default::default()
    };
    hod_pipeline::event::derive(&mut ev);
    let vars = p.eval_vars(&ev).unwrap();
    assert_eq!(hod_cel::display(vars.get("version").unwrap()), "\"1.2.0\"");
}

/// Each case: source, and substrings that must each appear in the diagnostics.
const ERROR_CASES: &[(&str, &str, &[&str])] = &[
    (
        "bad and duplicate step ids",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - {id: scan, run: x}\n      - {id: scan, run: y}\n      - {id: 2x, run: z}\n",
        &[
            r#"job a: step 2: id "scan" is already step 1's; ids are unique in a job"#,
            r#"job a: step 3: id: "2x" is not a valid step id"#,
        ],
    ),
    (
        "steps read only earlier steps",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        if: steps.later.result == \"success\"\n      - {id: later, run: y}\n      - run: z\n        if: steps.latr.result == \"success\"\n",
        &[
            r#"job a: step 1: if: steps.later: no step before this one has id "later""#,
            r#"job a: step 3: if: steps.latr: no step before this one has id "latr" (did you mean "steps.later"?)"#,
        ],
    ),
    (
        "steps outside a step",
        "version: 0\non: [push]\njobs:\n  a:\n    if: steps.x.result == \"success\"\n    steps: [{run: x}]\n",
        &[r#"job a: if: steps.x: only a step's if:, env and with can read the steps before it"#],
    ),
    (
        "step outputs are declared and typed",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: scan\n        run: x\n        outputs: {found: bool, n: int}\n      - run: y\n        if: steps.scan.outputs.fond\n      - run: z\n        if: steps.scan.outputs.n\n",
        &[
            r#"job a: step 2: if: step scan has no output "fond" (did you mean "steps.scan.outputs.found"?); it has found, n"#,
            r#"job a: step 3: if: must be bool, but "steps.scan.outputs.n" is int"#,
        ],
    ),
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
        "file paths in outputs",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        outputs: [dist/]\n",
        &[
            "7:18: job a: step 1: outputs: file paths are listed in `files:`; `outputs:` declares typed values",
        ],
    ),
    (
        "unknown output",
        "version: 0\non: [push]\njobs:\n  plan:\n    steps:\n      - run: x\n        outputs: {version: string, publish: bool, targets: list(string)}\n  rel:\n    needs: [plan]\n    if: jobs.plan.outputs.publsh\n    steps: [{run: x}]\n",
        &[
            r#"job rel: if: job plan has no output "publsh" (did you mean "jobs.plan.outputs.publish"?); it has version, publish, targets"#,
        ],
    ),
    (
        "output of a job that declares none",
        "version: 0\non: [push]\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    if: jobs.a.outputs.x\n    steps: [{run: x}]\n",
        &["job b: if: jobs.a.outputs.x: job a declares no outputs"],
    ),
    (
        "output of a job not needed",
        "version: 0\non: [push]\njobs:\n  plan:\n    steps:\n      - run: x\n        outputs: {v: string}\n  rel:\n    env: {V: '${{ jobs.plan.outputs.v }}'}\n    steps: [{run: x}]\n",
        &[r#"jobs.plan is only available to jobs that need "plan"; add it to needs"#],
    ),
    (
        "output used with the wrong type",
        "version: 0\non: [push]\njobs:\n  plan:\n    steps:\n      - run: x\n        outputs: {version: string, publish: bool, targets: list(string)}\n  rel:\n    needs: [plan]\n    if: jobs.plan.outputs.version\n    env: {N: '${{ jobs.plan.outputs.publish + \"x\" }}'}\n    steps: [{run: x}]\n",
        &[
            r#"job rel: if: must be bool, but "jobs.plan.outputs.version" is string"#,
            "found no matching overload for '_+_' applied to '(bool, string)'",
        ],
    ),
    (
        "bad output declarations",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        outputs: {v: str, 1x: string, in: bool}\n      - run: y\n        outputs: {w: int}\n      - run: z\n        outputs: {w: bool}\n",
        &[
            r#"job a: step 1: outputs: v: unknown type "str"; an output is one of string, bool, int, list(string)"#,
            r#"job a: step 1: outputs: "1x" is not a valid output name"#,
            r#"job a: step 1: outputs: "in" is a reserved word in expressions"#,
            r#"job a: step 3: output "w" is already declared by step 2"#,
        ],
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
        "version: 0\non: [push]\njobs:\n  a:\n    environment: prod\n    steps: [{run: x}]\n",
        &[r#"job a: "environment" is not supported in v0 yet"#],
    ),
    (
        "schedule in on",
        "version: 0\non:\n  schedule: {}\njobs:\n  a:\n    steps: [{run: x}]\n",
        &[
            "on: schedules aren't part of the pipeline: create them on the server with `hod schedule create`, and every pipeline runs on them",
        ],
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
        "Hod's own variables can't be set",
        "version: 0\non: [push]\njobs:\n  a:\n    env: {HOD_SHA: x, HOD_SERVER: x, CI: 'false'}\n    steps:\n      - run: x\n        env: {HOD: x}\n",
        &[
            "job a: env: HOD_SHA is set by Hod and can't be changed",
            "env: HOD is set by Hod",
        ],
    ),
    (
        "nor the ones Hod sets for some steps",
        "version: 0\non: [push]\njobs:\n  a:\n    env: {HOD_INPUTS: x, HOD_MODE: x}\n    steps: [{run: x}]\n",
        &["job a: env: HOD_INPUTS is set by Hod and can't be changed"],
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
        "step reports is future",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        reports: [junit.xml]\n",
        &[r#"step 1: "reports" is not supported in v0 yet"#],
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
        "a fresh job has no caches",
        "version: 0\non: [push]\njobs:\n  a:\n    fresh: true\n    cache: [npm]\n    steps:\n      - run: x\n        cache: {inputs: [a]}\n",
        &[
            "a fresh job restores no caches: drop its cache:, or fresh",
            "step 1: a fresh job's steps are never served from the cache",
        ],
    ),
    (
        "push needs a pattern",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        push: []\n",
        &["push needs at least one ref pattern"],
    ),
    (
        "secrets need a name",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: []\n",
        &["step 1: secrets must be a non-empty list of secret names"],
    ),
    (
        "job secrets need a name",
        "version: 0\non: [push]\njobs:\n  a:\n    secrets:\n    steps: [{run: x}]\n",
        &["job a: secrets must be a non-empty list"],
    ),
    (
        "secret names are identifiers",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [npm-token, '1X']\n",
        &[
            r#""npm-token" is not a valid secret name"#,
            r#""1X" is not a valid secret name"#,
        ],
    ),
    (
        "secret granted twice",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [A_KEY, {name: A_KEY, env: A}]\n",
        &["step 1: secrets: A_KEY is granted twice"],
    ),
    (
        "secret env is an identifier",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, env: a-b}]\n",
        &[r#"env "a-b" is not a valid variable name"#],
    ),
    (
        "secret env empty",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, env: \"\"}]\n",
        &["step 1: secrets: env must not be empty"],
    ),
    (
        "secret env blank on a job",
        "version: 0\non: [push]\njobs:\n  a:\n    secrets: [{name: A_KEY, env: '  '}]\n    steps: [{run: x}]\n",
        &["secrets: env must not be empty"],
    ),
    (
        "secret env can't be a builtin",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, env: HOD_SECRETS}]\n",
        &["HOD_SECRETS is set by Hod and can't be changed"],
    ),
    (
        "secret grant needs a name",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{env: A}]\n",
        &[r#"secrets: missing required key "name""#],
    ),
    (
        "secret grant keys",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, file: x}]\n",
        &[r#"unknown key "file""#],
    ),
    (
        "secret as is an identifier",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, as: a-b}]\n",
        &[r#"step 1: secrets: as "a-b" is not a valid secret name"#],
    ),
    (
        "secret as empty",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, as: ' '}]\n",
        &["step 1: secrets: as must not be empty"],
    ),
    (
        "two secrets granted as one name",
        "version: 0\non: [push]\njobs:\n  a:\n    secrets: [B_KEY]\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, as: B_KEY}]\n      - run: y\n        secrets: [{name: A_KEY, as: C_KEY}, {name: D_KEY, as: C_KEY}]\n",
        &[
            "step 1: secrets B_KEY and A_KEY are both granted as B_KEY",
            "step 2: secrets A_KEY and D_KEY are both granted as C_KEY",
        ],
    ),
    (
        "two secrets set one variable",
        "version: 0\non: [push]\njobs:\n  a:\n    secrets: [{name: A_KEY, env: TOKEN}]\n    steps:\n      - run: x\n        secrets: [{name: B_KEY, env: TOKEN}]\n",
        &["step 1: secrets A_KEY and B_KEY both set TOKEN"],
    ),
    (
        "secret env and env: clash",
        "version: 0\non: [push]\njobs:\n  a:\n    env: {TOKEN: x}\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, env: TOKEN}]\n",
        &["step 1: TOKEN is set by env: and by secret A_KEY"],
    ),
    (
        "secrets and cache don't mix",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [A_KEY]\n        cache: {inputs: [a]}\n",
        &["step 1: a step that has secrets is never cached, so it can't have cache:"],
    ),
    (
        "job secrets and step cache don't mix",
        "version: 0\non: [push]\njobs:\n  a:\n    secrets: [A_KEY]\n    steps:\n      - run: x\n      - run: y\n        cache: {inputs: [a]}\n",
        &["step 2: a step that has secrets is never cached"],
    ),
    (
        "identity needs an audience",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        identity: {name: aws}\n",
        &["step 1: identity: an audience is required"],
    ),
    (
        "identity is a map, not true",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        identity: true\n",
        &["step 1: identity must be { audience: ... } or a list"],
    ),
    (
        "identity names are identifiers",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        identity: {name: a-b, audience: x}\n",
        &["step 1: identity: \"a-b\" is not a valid name"],
    ),
    (
        "two identities need names",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        identity: [{audience: x}, {audience: y}]\n",
        &["step 1: identity: token is granted twice; give each grant a name"],
    ),
    (
        "identity takes name and audience only",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        identity: {audience: x, lifetime: 1h}\n",
        &["lifetime"],
    ),
    (
        "identity and cache don't mix",
        "version: 0\non: [push]\njobs:\n  a:\n    identity: {audience: x}\n    steps:\n      - run: x\n        cache: {inputs: [a]}\n",
        &["step 1: a step that has identity is never cached, so it can't have cache:"],
    ),
    (
        "the token file variable is Hod's",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        secrets: [{name: A_KEY, env: HOD_IDENTITY_TOKEN_FILE}]\n",
        &["HOD_IDENTITY_TOKEN_FILE is set by Hod"],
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
        "cache entry empty",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [{}]\n    steps: [{run: x}]\n",
        &["job a: cache: an empty entry; give paths and key_files, or a preset name"],
    ),
    (
        "cache entry null",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [~]\n    steps: [{run: x}]\n",
        &["job a: cache: an empty entry; give paths and key_files, or a preset name"],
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
    (
        "matrix not a list or map",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: linux\n    steps: [{run: x}]\n",
        &[r#"job a: matrix must be a list of mappings from keys to values, or one mapping"#],
    ),
    (
        "matrix entry not a map",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: [linux]\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: entry 1 must be a mapping from keys to values"#],
    ),
    (
        "matrix value list empty",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: []}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: os needs at least one value"#],
    ),
    (
        "matrix value not a scalar",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [{x: y}]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: os item must be a string"#],
    ),
    (
        "matrix value blank",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: ['  ']}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: os: values must not be empty or contain control characters"#],
    ),
    (
        "matrix bad key",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {go-version: [1]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: "go-version" is not a valid key"#],
    ),
    (
        "matrix duplicate",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix:\n      - {os: [linux, linux]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: "a (linux)" is listed twice (combinations 1 and 2)"#],
    ),
    (
        "matrix duplicate across entries",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix:\n      - {os: [linux], go: ['1']}\n      - {go: ['1'], os: [linux]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: "a (1, linux)" is listed twice"#],
    ),
    (
        "matrix name collision",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix:\n      - {x: ['p, q']}\n      - {x: [p], y: [q]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix: combinations 1 and 2 would both be named "a (p, q)""#],
    ),
    (
        "matrix too big",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {x: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17], y: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]}\n    steps: [{run: x}]\n",
        &[r#"job a: matrix makes 272 jobs; at most 256 are allowed"#],
    ),
    (
        "pipeline too big",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {x: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16], y: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]}\n    steps: [{run: x}]\n  b:\n    matrix: {x: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16], y: [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16]}\n    steps: [{run: x}]\n  c:\n    steps: [{run: x}]\n",
        &[r#"jobs: the pipeline has 513 jobs once matrices are expanded; at most 512 are allowed"#],
    ),
    (
        "matrix key in some entries",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix:\n      - {os: [linux], arch: [arm64]}\n      - {os: [macos]}\n    image: 'img:${{ matrix.arch }}'\n    steps: [{run: x}]\n",
        &[
            r#"job a: image: matrix.arch is set by only some of the job's matrix entries (not entry 2)"#,
        ],
    ),
    (
        "unknown matrix key",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [linux]}\n    if: matrix.oss == \"x\"\n    steps: [{run: x}]\n",
        &[r#"job a: if: unknown matrix key "matrix.oss" (did you mean "matrix.os"?)"#],
    ),
    (
        "matrix in a plain job",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - run: x\n        env: {OS: '${{ matrix.os }}'}\n",
        &[r#"job a: step 1: env.OS: matrix.os: this job has no matrix"#],
    ),
    (
        "matrix in vars",
        "version: 0\non: [push]\nvars:\n  v: 'matrix.os == \"x\"'\njobs:\n  a:\n    steps: [{run: x}]\n",
        &[r#"vars.v: vars can't read matrix.os"#],
    ),
    (
        "runs-on reads event",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [linux]}\n    runs-on: ['${{ event.sha }}']\n    steps: [{run: x}]\n",
        &[
            r#"job a: runs-on:"#,
            r#"runs-on is resolved when the pipeline compiles, so it can only read matrix.*"#,
        ],
    ),
    (
        "runs-on reads vars",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [linux]}\n    runs-on: ['${{ vars.x }}']\n    steps: [{run: x}]\n",
        &[
            r#"job a: runs-on: runs-on is resolved when the pipeline compiles, so it can only read matrix.*, not vars.x"#,
        ],
    ),
    (
        "runs-on expression without a matrix",
        "version: 0\non: [push]\njobs:\n  a:\n    runs-on: ['${{ event.sha }}']\n    steps: [{run: x}]\n",
        &[r#"job a: runs-on: ${{ }} is only allowed in a job with a matrix"#],
    ),
    (
        "fail_fast without a matrix",
        "version: 0\non: [push]\njobs:\n  a:\n    fail_fast: true\n    max_parallel: 2\n    steps: [{run: x}]\n",
        &[
            r#"job a: fail_fast only applies to a job with a matrix"#,
            r#"job a: max_parallel only applies to a job with a matrix"#,
        ],
    ),
    (
        "concurrency without a group",
        "version: 0\non: [push]\nconcurrency: {policy: skip}\njobs:\n  a:\n    concurrency: deploy\n    steps: [{run: x}]\n",
        &[
            r#"concurrency: missing required key "group""#,
            r#"job a: concurrency must be a mapping with group and policy"#,
        ],
    ),
    (
        "concurrency policies",
        "version: 0\non: [push]\nconcurrency: {group: g, policy: allow}\njobs:\n  a:\n    concurrency: {group: g, policy: allow}\n    steps: [{run: x}]\n  b:\n    concurrency: {group: g, policy: cancel_others}\n    steps: [{run: x}]\n",
        &[
            r#"concurrency: policy allow takes no group"#,
            r#"job a: concurrency: policy: allow only applies to the pipeline's concurrency"#,
            r#"job b: concurrency: policy: unknown policy "cancel_others" (did you mean "cancel_other"?)"#,
        ],
    ),
    (
        "concurrency group scope",
        "version: 0\non: [push]\nconcurrency: {group: '${{ matrix.os }}'}\njobs:\n  a:\n    steps: [{run: x}]\n  b:\n    needs: [a]\n    concurrency: {group: '${{ jobs.a.result }}', cancel: true}\n    steps: [{run: x}]\n",
        &[
            r#"concurrency: group: matrix.os: this job has no matrix"#,
            r#"job b: concurrency: group: a concurrency group can't read jobs.a"#,
            r#"job b: concurrency: unknown key "cancel""#,
        ],
    ),
    (
        "timeouts",
        "version: 0\non: [push]\njobs:\n  a:\n    timeout: 30\n    steps:\n      - run: x\n        timeout: 0s\n      - run: y\n        timeout: 30m1h\n",
        &[
            r#"job a: timeout: "30" is not a duration; write it like 90s, 30m or 1h30m"#,
            r#"job a: step 1: timeout must be at least 1s"#,
            r#"job a: step 2: timeout: "30m1h" is not a duration"#,
        ],
    ),
    (
        "retry rules",
        "version: 0\non: [push]\njobs:\n  a:\n    retry: 11\n    steps: [{run: x}]\n  b:\n    retry: [{when: timeout, exit_codes: [137]}, {when: [flaky]}, {max: 0, tries: 2}]\n    steps: [{run: x}]\n",
        &[
            r#"job a: retry is at most 10"#,
            r#"job b: retry: rule 1: exit_codes only match failures, so when must include failure or oom"#,
            r#"job b: retry: rule 2: when: unknown "flaky"; use failure, timeout, error or oom"#,
            r#"job b: retry: rule 3: max must be a whole number of at least 1"#,
            r#"job b: retry: rule 3: unknown key "tries""#,
        ],
    ),
    (
        "allow_failure",
        "version: 0\non: [push]\njobs:\n  a:\n    allow_failure: yes\n    steps:\n      - run: x\n        allow_failure: {exit_codes: [0, 256]}\n      - run: y\n        allow_failure: {codes: [1]}\n",
        &[
            r#"job a: allow_failure (or {exit_codes: [...]}) must be true or false"#,
            r#"job a: step 1: allow_failure: exit_codes: exit codes are whole numbers from 1 to 255"#,
            r#"job a: step 2: allow_failure: missing required key "exit_codes""#,
        ],
    ),
    (
        "max_parallel zero",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [linux]}\n    max_parallel: 0\n    steps: [{run: x}]\n",
        &[r#"job a: max_parallel must be a whole number of at least 1"#],
    ),
    (
        "needs one instance",
        "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [linux]}\n    steps: [{run: x}]\n  b:\n    needs: ['a (linux)']\n    steps: [{run: x}]\n",
        &[
            r#"job b: needs "a (linux)": needing one instance of a matrix isn't supported; need "a""#,
        ],
    ),
    (
        "bad services",
        "version: 0\non: [push]\njobs:\n  a:\n    services:\n      Postgres: postgres:17\n      localhost: redis\n      db: {env: {A: b}}\n      q: {image: x, command: run me, ports: [0, http], ready: {}, foo: 1}\n    steps: [{run: x}]\n",
        &[
            r#"job a: services: "Postgres" is not a valid service name"#,
            "job a: services: a service can't be named localhost",
            r#"job a: services.db: missing required key "image""#,
            "job a: services.q: command must be a list of arguments",
            r#"job a: services.q: ports: "0" is not a port number"#,
            r#"job a: services.q: ports: "http" is not a port number"#,
            "job a: services.q: ready: needs run or timeout",
            r#"unknown key "foo""#,
        ],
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
        p.condition(cond, &p.context(None, &ev, &vars, None))
            .unwrap(),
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
        p.condition(cond, &p.context(None, &ev, &vars, Some(&results)))
            .unwrap(),
        Tri::True
    );
}

#[test]
fn outputs_are_typed_for_the_jobs_that_need_them() {
    let src = "version: 0\non: [push]\njobs:\n  build-linux:\n    steps:\n      - run: x\n        outputs: {version: string, n: int}\n      - run: y\n        outputs: {targets: 'list( string )'}\n  rel:\n    needs: [build-linux]\n    if: 'jobs[\"build-linux\"].outputs.targets.exists(t, t == \"a\") && jobs[\"build-linux\"][\"outputs\"].n > 1'\n    env:\n      V: '${{ jobs[\"build-linux\"].outputs.version }}'\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let build = &p.ir.jobs[0];
    let declared: Vec<(&str, &str)> = build
        .steps
        .iter()
        .flat_map(|s| &s.outputs)
        .map(|o| (o.name.as_str(), o.r#type.as_str()))
        .collect();
    assert_eq!(
        declared,
        [
            ("version", "string"),
            ("n", "int"),
            ("targets", "list(string)")
        ]
    );
    let rel = &p.ir.jobs[1];
    assert_eq!(rel.condition.as_option().unwrap().result_type, "bool");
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
        .template(
            p.ir.jobs[0].image.as_option(),
            &p.context(None, &ev, &vars, None),
        )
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
fn identity_grants_expand_from_the_job_into_every_step() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    identity: {audience: sts.amazonaws.com}\n    steps:\n      - run: x\n      - run: y\n        identity: [{name: vault, audience: hod}, {name: token, audience: other}]\n  b:\n    steps: [{run: z}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let grants = |job: usize, step: usize| -> Vec<(String, String)> {
        p.ir.jobs[job].steps[step]
            .identities
            .iter()
            .map(|g| (g.name.clone(), g.audience.clone()))
            .collect()
    };
    let pair = |n: &str, a: &str| (n.to_string(), a.to_string());
    assert_eq!(grants(0, 0), [pair("token", "sts.amazonaws.com")]);
    assert_eq!(
        grants(0, 1),
        [pair("vault", "hod"), pair("token", "other")],
        "the step's own token wins over the job's"
    );
    assert!(grants(1, 0).is_empty());
    assert!(
        hod_pipeline::has_secrets(&p.ir.jobs[0]),
        "identity is a credential"
    );
    assert!(!hod_pipeline::has_secrets(&p.ir.jobs[1]));
}

#[test]
fn fresh_is_on_the_job() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    fresh: true\n    steps: [{run: x}]\n  b:\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    assert!(p.ir.jobs[0].fresh);
    assert!(!p.ir.jobs[1].fresh);
}

#[test]
fn credentials_are_secrets_identity_and_push_outside_pull_requests() {
    let src = "version: 0\non: [push]\njobs:\n  secret:\n    steps: [{run: x, secrets: [NPM_TOKEN]}]\n  identity:\n    steps: [{run: x, identity: {audience: sts.amazonaws.com}}]\n  push:\n    steps: [{run: x, push: [refs/tags/v*]}]\n  none:\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let holds = |name: &str, pr: bool| {
        let job = p.ir.jobs.iter().find(|j| j.name == name).unwrap();
        hod_pipeline::holds_credentials(job, pr)
    };
    for pr in [false, true] {
        assert!(holds("secret", pr));
        assert!(holds("identity", pr));
        assert!(!holds("none", pr));
    }
    assert!(holds("push", false));
    assert!(!holds("push", true), "pull requests get no push token");
}

#[test]
fn secret_grants_expand_from_the_job_into_every_step() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    matrix: {os: [x, y]}\n    secrets: [NPM_TOKEN, {name: SLACK, env: SLACK_TOKEN}]\n    steps:\n      - run: x\n      - run: y\n        secrets: [DEPLOY_KEY, {name: NPM_TOKEN, env: NODE_AUTH_TOKEN}]\n  b:\n    steps: [{run: z}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let grants = |job: usize, step: usize| -> Vec<(String, String)> {
        p.ir.jobs[job].steps[step]
            .secrets
            .iter()
            .map(|g| (g.name.clone(), g.env.clone()))
            .collect()
    };
    let pair = |n: &str, e: &str| (n.to_string(), e.to_string());
    for job in [0, 1] {
        assert_eq!(
            grants(job, 0),
            [pair("NPM_TOKEN", ""), pair("SLACK", "SLACK_TOKEN")]
        );
        assert_eq!(
            grants(job, 1),
            [
                pair("SLACK", "SLACK_TOKEN"),
                pair("DEPLOY_KEY", ""),
                pair("NPM_TOKEN", "NODE_AUTH_TOKEN")
            ]
        );
    }
    assert!(grants(2, 0).is_empty());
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
fn services_compile_with_the_short_form_and_matrix_values() {
    let src = "version: 0\non: [push]\njobs:\n  t:\n    matrix: {pg: ['16', '17']}\n    services:\n      postgres:\n        image: 'postgres:${{ matrix.pg }}'\n        env: {POSTGRES_PASSWORD: hod}\n        command: [-c, fsync=off]\n        ports: [5432]\n        ready: {run: pg_isready, timeout: 2m}\n      redis: redis:7\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let ev = ir::Event::default();
    let vars = p.eval_vars(&ev).unwrap();
    let job = &p.ir.jobs[1];
    let ctx = p.context(Some(job), &ev, &vars, None);
    let names: Vec<&str> = job.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["postgres", "redis"]);
    let pg = &job.services[0];
    assert_eq!(
        p.template(pg.image.as_option(), &ctx).unwrap().0,
        "postgres:17"
    );
    assert_eq!(pg.command.len(), 2);
    assert_eq!(pg.ports, [5432]);
    assert_eq!(pg.ready.as_option().unwrap().run, "pg_isready");
    assert_eq!(pg.ready_timeout_ms, 120_000);
    let redis = &job.services[1];
    assert_eq!(
        p.template(redis.image.as_option(), &ctx).unwrap().0,
        "redis:7"
    );
    assert!(redis.ready.as_option().is_none());
}

#[test]
fn job_caches_expand_presets_and_keep_inline_entries() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    cache:\n      - rust\n      - paths: [target, '${M2:-$HOME/.m2}']\n        key_files: ['**/pom.xml']\n    steps: [{run: x}]\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let c = &p.ir.jobs[0].dependency_caches;
    assert_eq!(c.len(), 2);
    assert_eq!(c[0].origin, "hod/presets/cache/rust@builtin");
    assert_eq!(c[0].key_files, ["**/Cargo.lock"]);
    assert!(c[0].paths[0].starts_with("${CARGO_HOME:-$HOME/.cargo}/"));
    assert_eq!(c[1].origin, "");
    assert_eq!(c[1].paths, ["target", "${M2:-$HOME/.m2}"]);
}

fn matrix_pipeline() -> Pipeline {
    compile_src(
        "version: 0\non: [push]\njobs:\n  build:\n    steps: [{run: x}]\n  test:\n    needs: [build]\n    matrix:\n      - os: [linux, macos]\n        go: ['1.9', '1.10', 1.20]\n      - {os: windows, go: '1.20'}\n    fail_fast: true\n    max_parallel: 2\n    runs-on: ['${{ matrix.os }}', 'go-${{ matrix.go }}']\n    image: 'golang:${{ matrix.go }}'\n    if: matrix.os != \"windows\" || event.sha != \"\"\n    steps: [{run: x}]\n  release:\n    needs: [test]\n    if: jobs.test.result == \"success\"\n    steps: [{run: x}]\n",
    )
    .unwrap_or_else(|d| panic!("{d}"))
}

#[test]
fn matrices_expand_into_named_instances() {
    let p = matrix_pipeline();
    let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "build",
            "release",
            "test (linux, 1.9)",
            "test (linux, 1.10)",
            "test (linux, 1.20)",
            "test (macos, 1.9)",
            "test (macos, 1.10)",
            "test (macos, 1.20)",
            "test (windows, 1.20)",
        ],
        "by key, instances in expansion order, values verbatim"
    );
    let t = &p.ir.jobs[4];
    let m = t.matrix.as_option().unwrap();
    assert_eq!(
        (m.job.as_str(), m.index, m.fail_fast, m.max_parallel),
        ("test", 3, true, 2)
    );
    let values: Vec<(&str, &str)> = m
        .values
        .iter()
        .map(|v| (v.key.as_str(), v.value.as_str()))
        .collect();
    assert_eq!(values, [("os", "linux"), ("go", "1.20")]);
    assert_eq!(t.runs_on, ["linux", "go-1.20"]);
    assert_eq!(t.needs, ["build"]);
    assert_eq!(hod_pipeline::job_key(t), "test");
    assert!(p.ir.jobs[0].matrix.as_option().is_none());
    assert_eq!(p.instances("test").count(), 7);
    assert_eq!(p.concrete_needs(&p.ir.jobs[1]).len(), 7);
    assert_eq!(p.concrete_needs(t), ["build"]);
}

#[test]
fn a_single_map_is_one_matrix_entry() {
    let p = compile_src(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {a: [x, y], b: z}\n    steps: [{run: x}]\n",
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let names: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(names, ["t (x, z)", "t (y, z)"]);
}

#[test]
fn matrix_values_reach_expressions() {
    let p = matrix_pipeline();
    let ev = ir::Event::default();
    let vars = p.eval_vars(&ev).unwrap();
    let windows =
        p.ir.jobs
            .iter()
            .find(|j| j.name == "test (windows, 1.20)")
            .unwrap();
    let ctx = p.context(Some(windows), &ev, &vars, None);
    assert_eq!(
        p.template(windows.image.as_option(), &ctx).unwrap().0,
        "golang:1.20"
    );
    assert_eq!(
        p.condition(windows.condition.as_option(), &ctx).unwrap(),
        Tri::False
    );
    let linux = &p.ir.jobs[2];
    let ctx = p.context(Some(linux), &ev, &vars, None);
    assert_eq!(
        p.condition(linux.condition.as_option(), &ctx).unwrap(),
        Tri::True
    );
}

fn results(rs: &[(&str, &str)]) -> std::collections::HashMap<String, ir::JobResult> {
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
fn matrix_results_aggregate() {
    let p = compile_src(
        "version: 0\non: [push]\njobs:\n  t:\n    matrix: {a: [x, y, z]}\n    steps: [{run: x}]\n  u:\n    steps: [{run: x}]\n",
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let agg = |rs: &[&str]| {
        let named: Vec<(String, &str)> = ["t (x)", "t (y)", "t (z)"]
            .iter()
            .zip(rs)
            .map(|(n, r)| (n.to_string(), *r))
            .collect();
        let named: Vec<(&str, &str)> = named.iter().map(|(n, r)| (n.as_str(), *r)).collect();
        p.aggregate(&results(&named))
            .get("t")
            .map(|r| r.result.clone())
    };
    assert_eq!(
        agg(&["success", "skipped", "success"]).as_deref(),
        Some("success")
    );
    assert_eq!(
        agg(&["success", "failure", "cancelled"]).as_deref(),
        Some("failure")
    );
    assert_eq!(
        agg(&["success", "cancelled", "skipped"]).as_deref(),
        Some("cancelled")
    );
    assert_eq!(
        agg(&["skipped", "skipped", "skipped"]).as_deref(),
        Some("skipped")
    );
    assert_eq!(
        agg(&["success", "success"]),
        None,
        "not every instance has ended"
    );
    let plain = p.aggregate(&results(&[("u", "failure")]));
    assert_eq!(plain["u"].result, "failure");
}

#[test]
fn needing_a_matrix_waits_for_and_reads_all_of_it() {
    use hod_pipeline::{Decision, Skip, decide_job};
    let p = matrix_pipeline();
    let ev = ir::Event::default();
    let vars = p.eval_vars(&ev).unwrap();
    let release = p.ir.jobs.iter().find(|j| j.name == "release").unwrap();
    let mut rs: Vec<(String, &str)> = p
        .instances("test")
        .map(|j| (j.name.clone(), "success"))
        .collect();
    rs[6].1 = "skipped";
    let named: Vec<(&str, &str)> = rs.iter().map(|(n, r)| (n.as_str(), *r)).collect();
    assert_eq!(
        decide_job(&p, release, &ev, &vars, &results(&named)),
        Decision::Run
    );
    let mut named = named.clone();
    named[2].1 = "failure";
    // release reads jobs.test, so it decides for itself: its if is false.
    assert_eq!(
        decide_job(&p, release, &ev, &vars, &results(&named)),
        Decision::Skip(
            Skip::Condition,
            "if: jobs.test.result == \"success\" is false".into()
        )
    );
}

/// The examples in docs/examples that use only what is built compile, as
/// `hod validate` checks. hod-pipeline.yaml and hod-pipeline-advanced.yaml
/// sketch syntax still to come (`uses:`, `environment:`).
#[test]
fn the_docs_examples_compile() {
    for name in [
        "hod-pipeline-outputs.yaml",
        "hod-pipeline-secrets.yaml",
        "static-site.yaml",
    ] {
        let path = format!("{}/../../docs/examples/{name}", env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(&path).unwrap();
        compile(name, &src, &mut checker()).unwrap_or_else(|d| panic!("{name}: {d}"));
    }
}

/// The starter pipeline a project with no runs offers in the web UI
/// (design/connect-repository.md, section 8) compiles: `check` on pushes
/// and pull requests, and `deploy`, with one secret, only on pushes to the
/// default branch.
#[test]
fn the_ui_starter_pipeline_compiles() {
    use hod_pipeline::{Decision, Skip, decide_job};
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../ui/src/lib/starter-pipeline.yaml"
    ))
    .unwrap();
    let p =
        compile("starter-pipeline.yaml", &src, &mut checker()).unwrap_or_else(|d| panic!("{d}"));
    let jobs: Vec<&str> = p.ir.jobs.iter().map(|j| j.name.as_str()).collect();
    assert_eq!(jobs, ["check", "deploy"]);
    let deploy = &p.ir.jobs[1];
    let event = |kind: &str, branch: &str| {
        let mut ev = ir::Event {
            r#type: kind.into(),
            branch: branch.into(),
            repository: buffa::MessageField::some(ir::Repository {
                default_branch: "main".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        hod_pipeline::event::derive(&mut ev);
        ev
    };
    let decide = |ev: &ir::Event| {
        let vars = p.eval_vars(ev).unwrap();
        decide_job(&p, deploy, ev, &vars, &results(&[("check", "success")]))
    };
    assert_eq!(decide(&event("push", "main")), Decision::Run);
    for ev in [event("push", "feature"), event("pull_request", "")] {
        assert!(
            matches!(decide(&ev), Decision::Skip(Skip::Condition, _)),
            "deploy ran for {ev:?}"
        );
    }
}

#[test]
fn steps_read_the_steps_before_them() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: scan\n        run: x\n        outputs: {found: bool, n: int}\n      - run: y\n        if: steps.scan.result == \"success\" && steps.scan.outputs.found\n        env:\n          N: ${{ steps.scan.outputs.n }}\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let steps = &p.ir.jobs[0].steps;
    assert_eq!(steps[0].id, "scan");
    assert_eq!(steps[1].id, "");
    assert_eq!(steps[1].condition.as_option().unwrap().result_type, "bool");
}

#[test]
fn steps_read_by_index() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: scan\n        run: x\n        outputs: {found: bool}\n      - run: y\n        if: steps[\"scan\"][\"outputs\"][\"found\"] && steps[\"scan\"].result == \"success\"\n";
    let p = compile_src(src).unwrap_or_else(|d| panic!("{d}"));
    let x = p.ir.jobs[0].steps[1].condition.as_option().unwrap();
    assert_eq!(x.result_type, "bool");
}

/// Every value the key lists name for an enum compiles, so the lists (and
/// the JSON Schema checked against them) can't promise a value the
/// compiler refuses.
#[test]
fn the_listed_enum_values_compile() {
    use hod_pipeline::keys::{CONCURRENCY_POLICIES, RETRY_WHEN};
    for policy in CONCURRENCY_POLICIES {
        let group = if *policy == "allow" {
            ""
        } else {
            "\n  group: g"
        };
        let src = format!(
            "version: 0\non: [push]\nconcurrency:\n  policy: {policy}{group}\njobs:\n  a:\n    steps:\n      - run: x\n"
        );
        assert!(compile_src(&src).is_ok(), "policy {policy}");
    }
    for when in RETRY_WHEN {
        let src = format!(
            "version: 0\non: [push]\njobs:\n  a:\n    retry: [{{when: [{when}]}}]\n    steps:\n      - run: x\n"
        );
        assert!(compile_src(&src).is_ok(), "when {when}");
    }
}
