//! Compiling pipelines that use local step components (`uses:`,
//! design/components.md), with the repository's files in memory.

use hod_cel::Checker;
use hod_pipeline::{MapFiles, Pipeline, compile_with_files, ir};

fn checker() -> Checker {
    Checker::new(hod_proto::DESCRIPTOR_SET).expect("checker")
}

const SETUP: &str = r#"name: setup-tool
runs: job
entrypoint: bin/setup
inputs:
  version: string
  verbose: {type: bool, default: "false"}
  extra: {type: list(string), default: [a, b]}
  retries: {type: int, default: "2"}
outputs: {version: string, found: bool}
exports:
  path: true
  env: [TOOL_HOME]
requires: [tar]
post: {entrypoint: bin/cleanup}
"#;

const NOTIFY: &str = r#"name: notify
image: alpine:3.22
entrypoint: notify.sh
shell: sh
inputs: {message: string}
needs: {secrets: [SLACK_TOKEN], network: [slack.com]}
outputs: {ts: string}
"#;

/// The repository: two good components and whatever `extra` adds.
fn files(extra: &[File]) -> MapFiles {
    let mut f = MapFiles::default();
    f.insert(".hod/components/setup/component.yaml", SETUP, false);
    f.insert(".hod/components/setup/bin/setup", "#!/bin/sh\n", true);
    f.insert(".hod/components/setup/bin/cleanup", "#!/bin/sh\n", true);
    f.insert(".hod/components/notify/component.yaml", NOTIFY, false);
    f.insert(".hod/components/notify/notify.sh", "echo hi\n", false);
    for (path, contents, exec) in extra {
        f.insert(path, *contents, *exec);
    }
    f
}

fn compile(src: &str, files: &MapFiles) -> Result<Pipeline, String> {
    compile_with_files(".hod/pipeline.yaml", src, files, &mut checker()).map_err(|d| d.to_string())
}

fn pipeline(steps: &str) -> String {
    format!("version: 0\non: [push]\njobs:\n  a:\n    steps:\n{steps}")
}

#[test]
fn a_component_compiles_into_its_step() {
    let src = pipeline(
        r#"      - id: tool
        uses: ./.hod/components/setup/
        with: {version: "1.2", extra: [x]}
      - run: echo "$V"
        if: steps.tool.outputs.found
        env: {V: '${{ steps.tool.outputs.version }}'}
      - uses: ./.hod/components/notify
        with: {message: '${{ "built " + event.sha }}'}
        secrets: [SLACK_TOKEN]
"#,
    );
    let p = compile(&src, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let steps = &p.ir.jobs[0].steps;
    let c = steps[0].component.as_option().unwrap();
    assert_eq!(c.origin, "./.hod/components/setup");
    assert_eq!(c.runs, ir::ComponentRuns::COMPONENT_RUNS_JOB);
    assert_eq!(c.entrypoint, "bin/setup");
    assert_eq!(c.requires, ["tar"]);
    assert_eq!(c.post.as_option().unwrap().timeout_ms, 5 * 60 * 1000);
    let x = c.exports.as_option().unwrap();
    assert!(x.path);
    assert_eq!(x.env, ["TOOL_HOME"]);
    assert_eq!(steps[0].name, "setup-tool");
    // Every input is there: the given ones, and defaults filled in.
    let literal = |name: &str| -> String {
        use ir::__buffa::oneof::template_part::Part;
        match &steps[0].with[name].parts[0].part {
            Some(Part::Literal(s)) => s.clone(),
            other => panic!("{name}: {other:?}"),
        }
    };
    assert_eq!(literal("version"), "1.2");
    assert_eq!(literal("verbose"), "false");
    assert_eq!(literal("extra"), r#"["x"]"#);
    assert_eq!(literal("retries"), "2");
    let n = steps[2].component.as_option().unwrap();
    assert_eq!(n.runs, ir::ComponentRuns::COMPONENT_RUNS_CONTAINER);
    assert_eq!(n.image, "alpine:3.22");
    assert_eq!(n.network, ["slack.com"]);
    assert!(n.exports.as_option().is_none());
}

#[test]
fn a_step_grants_a_component_its_secret_under_the_components_name() {
    let src = pipeline(
        r#"      - uses: ./.hod/components/notify
        with: {message: hi}
        secrets: [{name: TEAM_SLACK, as: SLACK_TOKEN, env: SLACK}]
      - run: x
        secrets: [{name: TEAM_SLACK, as: TEAM_SLACK}]
"#,
    );
    let p = compile(&src, &files(&[])).unwrap_or_else(|d| panic!("{d}"));
    let steps = &p.ir.jobs[0].steps;
    let g = &steps[0].secrets[0];
    assert_eq!(
        (
            g.name.as_str(),
            hod_pipeline::secret_file(g),
            g.env.as_str()
        ),
        ("TEAM_SLACK", "SLACK_TOKEN", "SLACK")
    );
    // `as:` its own name is the plain grant.
    assert_eq!(steps[1].secrets[0].file, "");
}

/// Each case: the steps of job a (or a whole pipeline, starting with
/// "version"), extra files, and substrings the diagnostics must contain.
/// A file in the repository: path, contents, executable.
type File = (&'static str, &'static str, bool);

const ERROR_CASES: &[(&str, &str, &[File], &[&str])] = &[
    (
        "published, with no lock",
        "      - uses: hod/setup-go@v1\n",
        &[],
        &["job a: step 1: uses: hod/setup-go@v1 isn't locked: there is no hod.lock"],
    ),
    (
        "neither a path nor published",
        "      - uses: hod/setup-go\n",
        &[],
        &[
            r#"job a: step 1: uses: "hod/setup-go": a component is a path in the repository starting with ./"#,
        ],
    ),
    (
        "outside the repository",
        "      - uses: ./../x\n",
        &[],
        &[r#"can't leave the repository or use "..""#],
    ),
    (
        "no component there",
        "      - uses: ./.hod/components/none\n      - uses: ./.hod/components/setup/bin\n",
        &[],
        &[
            "job a: step 1: uses: there is no component at ./.hod/components/none",
            "job a: step 2: uses: ./.hod/components/setup/bin has no component.yaml",
        ],
    ),
    (
        "problems in component.yaml",
        "      - uses: ./.hod/components/bad\n        with: {x: 1}\n",
        &[
            (
                ".hod/components/bad/component.yaml",
                "name: bad\nruns: vm\nentrypoint: run.sh\nimage: alpine\nuser: admin\nshould: 1\ninputs: {x: number, X: string, 2a: int}\n",
                false,
            ),
            (".hod/components/bad/run.sh", "echo\n", false),
        ],
        &[
            r#".hod/components/bad/component.yaml:2:7: runs: "vm": a component runs as "container""#,
            r#".hod/components/bad/component.yaml:3:13: entrypoint: run.sh isn't executable: make it executable (git update-index --chmod=+x .hod/components/bad/run.sh), or set shell:"#,
            r#".hod/components/bad/component.yaml:5:7: user: "admin": the only choice is root"#,
            r#".hod/components/bad/component.yaml:6:1: component: unknown key "should""#,
            r#"inputs: x: unknown type "number"; an input is one of string, bool, int, list(string)"#,
            r#"inputs: "2a" is not a valid input name"#,
            ".hod/pipeline.yaml:6:15: job a: step 1: uses: ./.hod/components/bad has problems, reported in its component.yaml",
        ],
    ),
    (
        "exports",
        "      - uses: ./.hod/components/files-c\n      - uses: ./.hod/components/files-j\n",
        &[
            (
                ".hod/components/files-c/component.yaml",
                "name: c\nimage: alpine\nentrypoint: /bin/x\nneeds: {secrets: [T]}\nexports: {files: [{name: rc, path: ~/.rc, secret: T}]}\n",
                false,
            ),
            (
                ".hod/components/files-j/component.yaml",
                "name: j\nruns: job\nentrypoint: x\nshell: sh\nexports: {env: [LD_PRELOAD, PATH, HOD_X, BASH_ENV, HOME, KUBECONFIG, npm_config_node_options, GOFLAGS, OK], files: [{name: 1rc, path: /etc/rc, secret: U}]}\n",
                false,
            ),
            (".hod/components/files-j/x", "", false),
        ],
        &[
            "exports: a runs: container component can't change later steps' environment; declare an output",
            "exports: env: LD_PRELOAD can make programs load or run other code",
            "exports: env: PATH: export directories with `path: true` instead",
            "exports: env: HOD_X: Hod sets this",
            "exports: env: BASH_ENV can make programs load or run other code",
            "exports: env: HOME can make programs load or run other code",
            "exports: env: KUBECONFIG can make programs load or run other code",
            "exports: env: npm_config_node_options can make programs load or run other code",
            "exports: env: GOFLAGS can make programs load or run other code",
            r#"exports: files: name "1rc": letters, digits and _"#,
            r#"exports: files: path "/etc/rc": a path under the step's home, such as ~/.npmrc"#,
            "exports: files: secret U must be in needs: secrets",
        ],
    ),
    (
        "image and runs",
        "      - uses: ./.hod/components/job-image\n      - uses: ./.hod/components/no-image\n",
        &[
            (
                ".hod/components/job-image/component.yaml",
                "name: j\nruns: job\nimage: alpine\nentrypoint: /bin/x\n",
                false,
            ),
            (
                ".hod/components/no-image/component.yaml",
                "name: n\nentrypoint: /bin/x\n",
                false,
            ),
        ],
        &[
            "image: a runs: job component runs in the job's own image",
            r#"entrypoint: "/bin/x": a runs: job component's entrypoint is a path in its own directory"#,
            "component: a runs: container component needs image:, a prebuilt image that has sh",
        ],
    ),
    (
        "with: checked against the inputs",
        "      - uses: ./.hod/components/setup\n        with: {verison: \"1\", verbose: maybe, retries: '${{ \"x\" }}', extra: 'a ${{ event.sha }}'}\n",
        &[],
        &[
            r#"job a: step 1: with: ./.hod/components/setup has no input "verison" (did you mean "version"?); it takes version, verbose, extra, retries"#,
            r#"job a: step 1: with: missing input "version" (string), which ./.hod/components/setup requires"#,
            r#"job a: step 1: with: verbose: "maybe" isn't a bool"#,
            r#"job a: step 1: with: retries: the input is int, but "\"x\"" is string"#,
            "job a: step 1: with: extra: a list(string) input takes a literal or one ${{ }} expression, not text around one",
        ],
    ),
    (
        "uses: steps take no run: or cache:, and with: needs uses:",
        "      - uses: ./.hod/components/setup\n        run: x\n        cache: {inputs: [a]}\n        with: {version: \"1\"}\n      - run: y\n        with: {a: b}\n",
        &[],
        &[
            "job a: step 1: a step has run: or uses:, not both",
            "job a: step 1: a uses: step can't have cache:",
            "job a: step 2: with: passes inputs to a component, so it needs uses:",
        ],
    ),
    (
        "uses: steps take no push:",
        "      - uses: ./.hod/components/setup\n        with: {version: \"1\"}\n        push: [refs/tags/v*]\n",
        &[],
        &["job a: step 1: a uses: step can't have push: yet; push from a run: step"],
    ),
    (
        "a component's needs must be granted",
        "      - uses: ./.hod/components/notify\n        with: {message: hi}\n",
        &[],
        &[
            "job a: step 1: ./.hod/components/notify needs secret SLACK_TOKEN; grant it with secrets: [SLACK_TOKEN]",
        ],
    ),
    (
        "exports come from one place",
        "version: 0\non: [push]\njobs:\n  a:\n    env: {TOOL_HOME: x}\n    steps:\n      - uses: ./.hod/components/setup\n        with: {version: \"1\"}\n      - uses: ./.hod/components/setup\n        with: {version: \"2\"}\n      - run: y\n        env: {PATH: /x}\n",
        &[],
        &[
            "job a: step 1: its component exports TOOL_HOME, which the job's env: sets; set it in one place",
            "job a: step 2: its component exports TOOL_HOME, as step 1's does",
            "job a: step 3: env: PATH is exported by step 1's component",
        ],
    ),
    (
        "re-declared outputs match the component's",
        "      - uses: ./.hod/components/setup\n        with: {version: \"1\"}\n        outputs: {version: int, size: int}\n",
        &[],
        &[
            "job a: step 1: outputs: version is a string in ./.hod/components/setup, not a int",
            r#"job a: step 1: outputs: ./.hod/components/setup has no output "size"; it has version, found"#,
        ],
    ),
    (
        "component step outputs are typed for later steps",
        "      - id: t\n        uses: ./.hod/components/setup\n        with: {version: \"1\"}\n      - run: y\n        if: steps.t.outputs.version\n",
        &[],
        &[r#"job a: step 2: if: must be bool, but "steps.t.outputs.version" is string"#],
    ),
    (
        "destinations are string inputs; network inputs name string inputs",
        "      - uses: ./.hod/components/bad\n",
        &[(
            ".hod/components/bad/component.yaml",
            "name: bad\nruns: container\nimage: alpine:3.22\nentrypoint: /x\ninputs:\n  n: {type: int, default: 1, destination: true}\n  l: {type: list(string), default: []}\nneeds: {network: [inputs.l, inputs.registy, inputs.n]}\n",
            false,
        )],
        &[
            "inputs: n: destination: only a step component's string input can be a destination",
            "needs: network: inputs.l: input l is a list(string); a host comes from a string input",
            r#"needs: network: inputs.registy: the component has no input "registy""#,
            "needs: network: inputs.n: input n is a int",
        ],
    ),
    (
        "a network input is known when the job starts",
        "      - id: v\n        run: x\n        outputs: {url: string}\n      - uses: ./.hod/components/publish\n        with: {registry: \"${{ steps.v.outputs.url }}\"}\n        secrets: [NPM_TOKEN]\n",
        &[(".hod/components/publish/component.yaml", PUBLISH, false)],
        &[
            "job a: step 2: with: registry: steps.v: ./.hod/components/publish talks to this input's host, which the egress guard must know when the job starts",
        ],
    ),
];

/// A publish component: its registry input is where it sends the token,
/// and the host it talks to.
const PUBLISH: &str = r#"name: publish
runs: container
image: alpine:3.22
entrypoint: /publish
inputs:
  registry: {type: string, default: "https://registry.npmjs.org/", destination: true}
  tag: {type: string, default: latest}
needs: {secrets: [NPM_TOKEN], network: [inputs.registry, telemetry.example.com]}
"#;

#[test]
fn destinations_and_network_inputs_compile_into_the_component() {
    let src = "version: 0\non: [push]\nvars: {domain: \"'acme.internal'\"}\njobs:\n  a:\n    steps:\n      - uses: ./.hod/components/publish\n        with: {registry: \"https://npm.${{ vars.domain }}/\"}\n        secrets: [NPM_TOKEN]\n";
    let files = files(&[(".hod/components/publish/component.yaml", PUBLISH, false)]);
    let p = compile(src, &files).unwrap();
    let c = p.ir.jobs[0].steps[0].component.as_option().unwrap();
    assert_eq!(c.network, ["telemetry.example.com"]);
    assert_eq!(c.network_inputs, ["registry"]);
    assert_eq!(c.destinations.len(), 1);
    assert_eq!(c.destinations[0].name, "registry");
    assert_eq!(
        c.destinations[0].default.as_deref(),
        Some("https://registry.npmjs.org/")
    );
}

#[test]
fn component_errors() {
    let mut failures = Vec::new();
    for (name, steps, extra, want) in ERROR_CASES {
        let src = if steps.starts_with("version") {
            steps.to_string()
        } else {
            pipeline(steps)
        };
        let got = match compile(&src, &files(extra)) {
            Ok(_) => String::from("<compiled without errors>"),
            Err(d) => d,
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
fn component_refs_lists_local_components() {
    let src = pipeline(
        "      - uses: ./.hod/components/setup/\n      - uses: ./.hod/components/setup\n      - uses: hod/x@v1\n      - uses: ./.hod//components/notify\n",
    );
    assert_eq!(
        hod_pipeline::component_refs(&src),
        [".hod/components/setup", ".hod/components/notify"]
    );
}

#[test]
fn posts_are_named_after_the_steps() {
    let src = pipeline(
        "      - uses: ./.hod/components/setup\n        with: {version: \"1\"}\n      - run: echo hi\n      - name: again\n        uses: ./.hod/components/clean\n",
    );
    let extra = [
        (
            ".hod/components/clean/component.yaml",
            "name: clean\nruns: job\nentrypoint: run\npost: {entrypoint: run, timeout: 1m}\n",
            false,
        ),
        (".hod/components/clean/run", "", true),
    ];
    let p = compile(&src, &files(&extra)).unwrap_or_else(|d| panic!("{d}"));
    let job = &p.ir.jobs[0];
    assert_eq!(
        hod_pipeline::step_names(job),
        [
            "setup-tool",
            "echo hi",
            "again",
            "post: again",
            "post: setup-tool"
        ]
    );
    assert_eq!(hod_pipeline::post_ms(job), 5 * 60 * 1000 + 60 * 1000);
}

/// Links in a component resolve inside the repository: to the component's
/// own files or anywhere else in the repo, never outside it.
#[test]
fn links_in_components_stay_in_the_repository() {
    let mut f = files(&[]);
    f.insert("scripts/tool.sh", "echo hi\n", true);
    f.insert(
        ".hod/components/linked/component.yaml",
        "name: linked\nruns: job\nentrypoint: run\n",
        false,
    );
    f.insert_link(".hod/components/linked/run", "lib/tool.sh");
    f.insert_link(".hod/components/linked/lib", "../../../scripts");
    f.insert_link(".hod/components/alias", "setup");
    let src = pipeline(
        "      - uses: ./.hod/components/linked\n      - uses: ./.hod/components/alias\n        with: {version: \"1\"}\n",
    );
    let p = compile(&src, &f).unwrap_or_else(|d| panic!("{d}"));
    let c = p.ir.jobs[0].steps[1].component.as_option().unwrap();
    assert_eq!(c.origin, "./.hod/components/alias");
    assert_eq!(c.name, "setup-tool");

    f.insert_link(".hod/components/linked/out", "../../../../etc/passwd");
    f.insert_link(".hod/components/linked/abs", "/etc/passwd");
    f.insert_link(".hod/components/linked/gone", "nothing");
    let got = compile(&src, &f).err().unwrap_or_default();
    for want in [
        ".hod/components/linked/out -> ../../../../etc/passwd: a link must point inside the repository",
        ".hod/components/linked/abs -> /etc/passwd: a link must point inside the repository",
        ".hod/components/linked/gone -> nothing: the link points at nothing",
    ] {
        assert!(got.contains(want), "missing {want:?} in:\n{got}");
    }
}

const DIGEST: &str = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PINNED: &str = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn lock(entries: &[(&str, &str)]) -> String {
    let mut l = hod_pipeline::lock::Lock::default();
    for (name, digest) in entries {
        l.components.insert(
            (*name).to_owned(),
            hod_pipeline::lock::Entry {
                version: "1.2.0".into(),
                repository: "ghcr.io/hod/c/setup".into(),
                digest: (*digest).to_owned(),
                signer: "key:hod".into(),
                ..Default::default()
            },
        );
    }
    l.to_yaml()
}

fn published(digest: &str, manifest: &str) -> hod_pipeline::Published {
    let mut p = hod_pipeline::Published::default();
    let dir = hod_pipeline::Published::dir(digest);
    p.files
        .insert(&format!("{dir}/component.yaml"), manifest, false);
    p.files
        .insert(&format!("{dir}/bin/setup"), "#!/bin/sh\n", true);
    p.files
        .insert(&format!("{dir}/bin/cleanup"), "#!/bin/sh\n", true);
    p.files.insert(&format!("{dir}/notify.sh"), "echo\n", false);
    p
}

fn compile_published(
    src: &str,
    files: &MapFiles,
    p: &hod_pipeline::Published,
) -> Result<Pipeline, String> {
    hod_pipeline::compile_with_published(".hod/pipeline.yaml", src, files, p, &mut checker())
        .map_err(|d| d.to_string())
}

#[test]
fn a_published_component_compiles_from_the_lock() {
    let src = pipeline("      - uses: hod/setup@v1\n        with: {version: \"1.2\"}\n");
    let mut f = files(&[]);
    f.insert("hod.lock", lock(&[("hod/setup@v1", DIGEST)]), false);
    let p =
        compile_published(&src, &f, &published(DIGEST, SETUP)).unwrap_or_else(|d| panic!("{d}"));
    let c = p.ir.jobs[0].steps[0].component.as_option().unwrap();
    assert_eq!(c.origin, "hod/setup@v1");
    assert_eq!(c.entrypoint, "bin/setup");
    let pc = c.published.as_option().unwrap();
    assert_eq!(
        (pc.digest.as_str(), pc.version.as_str(), pc.signer.as_str()),
        (DIGEST, "1.2.0", "key:hod")
    );
}

#[test]
fn a_published_component_must_be_locked_and_fetched() {
    let src = pipeline("      - uses: hod/setup@v1\n        with: {version: \"1.2\"}\n");
    let p = published(DIGEST, SETUP);
    let e = compile_published(&src, &files(&[]), &p).err().unwrap();
    assert!(
        e.contains("isn't locked: there is no hod.lock; run hod component update"),
        "{e}"
    );

    let mut f = files(&[]);
    f.insert("hod.lock", lock(&[("hod/other@v1", DIGEST)]), false);
    let e = compile_published(&src, &f, &p).err().unwrap();
    assert!(e.contains("hod/setup@v1 isn't in hod.lock"), "{e}");

    let mut f = files(&[]);
    f.insert("hod.lock", lock(&[("hod/setup@v1", PINNED)]), false);
    let e = compile_published(&src, &f, &p).err().unwrap();
    assert!(e.contains("weren't fetched"), "{e}");

    let mut f = files(&[]);
    f.insert("hod.lock", "version: 3\n", false);
    let e = compile_published(&src, &f, &p).err().unwrap();
    assert!(e.contains("hod.lock") && e.contains("version 3"), "{e}");
}

#[test]
fn a_published_container_component_has_a_pinned_image() {
    let src = pipeline(
        "      - uses: hod/notify@v1\n        with: {message: hi}\n        secrets: [SLACK_TOKEN]\n",
    );
    let mut f = files(&[]);
    f.insert("hod.lock", lock(&[("hod/notify@v1", DIGEST)]), false);
    let e = compile_published(&src, &f, &published(DIGEST, NOTIFY))
        .err()
        .unwrap();
    assert!(
        e.contains("hod/notify@v1 (component.yaml)") && e.contains("isn't pinned"),
        "{e}"
    );
    let pinned = NOTIFY.replace("alpine:3.22", &format!("alpine:3.22@{PINNED}"));
    compile_published(&src, &f, &published(DIGEST, &pinned)).unwrap_or_else(|d| panic!("{d}"));
}

/// A step whose component can't be read has its problem reported once:
/// reads of its outputs aren't reported as well. `hod component publish`
/// relies on it, ignoring components that aren't locked yet.
#[test]
fn a_missing_component_reports_once() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: h\n        uses: hod/hello@v1\n      - run: echo \"$M\"\n        env: {M: '${{ steps.h.outputs.message }}'}\n";
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let Err(d) = hod_pipeline::compile("p.yaml", src, &mut checker) else {
        panic!("compiled");
    };
    assert_eq!(d.items.len(), 1, "{d}");
    assert!(d.items[0].message.contains("hod/hello@v1"), "{d}");
}

/// A step without a component still has its undeclared outputs reported.
#[test]
fn an_empty_run_step_has_no_unknown_outputs() {
    let src = "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - id: s\n        run: ''\n      - run: x\n        if: steps.s.outputs.typo\n";
    let mut checker = hod_cel::Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    let Err(d) = hod_pipeline::compile("p.yaml", src, &mut checker) else {
        panic!("compiled");
    };
    assert!(d.to_string().contains("steps.s.outputs.typo"), "{d}");
}
