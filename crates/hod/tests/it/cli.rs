//! End-to-end tests of the hod binary.

use std::path::PathBuf;
use std::process::{Command, Output};

fn repo() -> PathBuf {
    PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn hod(args: &[&str]) -> Output {
    crate::hod_cmd()
        .args(args)
        .current_dir(repo())
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

fn temp_file(name: &str, contents: &str) -> String {
    let path = crate::tmp(name);
    std::fs::write(&path, contents).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn validate_ok() {
    let out = hod(&["validate"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(
        text(&out.stdout).starts_with(".hod/pipeline.yaml: ok ("),
        "{}",
        text(&out.stdout)
    );
}

/// The docs site's pages (docs/content), recursively.
fn doc_pages() -> Vec<PathBuf> {
    fn walk(dir: &std::path::Path, out: &mut Vec<PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("md" | "mdx")
            ) {
                out.push(path);
            }
        }
    }
    let mut pages = Vec::new();
    walk(&repo().join("docs/content"), &mut pages);
    pages.sort();
    pages
}

/// The pipelines in the README and in the docs compile, so they can't
/// drift from the format.
#[test]
fn doc_pipelines_validate() {
    let mut docs = vec![repo().join("README.md")];
    docs.extend(doc_pages());
    let mut pipelines = Vec::new();
    for doc in &docs {
        let text = std::fs::read_to_string(doc).unwrap();
        pipelines.extend(
            text.split("```yaml\n")
                .skip(1)
                .filter_map(|b| b.split("```").next())
                .filter(|b| b.lines().any(|l| l == "version: 0"))
                .map(|p| (doc.clone(), p.to_owned())),
        );
    }
    // The README's, the home page's and the getting-started pages' at least.
    assert!(pipelines.len() >= 6, "{} pipelines", pipelines.len());
    for (i, (doc, p)) in pipelines.iter().enumerate() {
        let file = temp_file(&format!("doc-pipeline-{i}.yaml"), p);
        let out = hod(&["validate", "--file", &file]);
        assert!(
            out.status.success(),
            "{}:\n{p}\n{}",
            doc.display(),
            text(&out.stderr)
        );
    }
}

/// The page on writing a first pipeline lists every event field and every
/// variable Hod sets.
#[test]
fn docs_list_every_event_field_and_variable() {
    const PAGE: &str = "docs/content/start/first-pipeline.md";
    let guide = std::fs::read_to_string(repo().join(PAGE)).unwrap();
    let proto = std::fs::read_to_string(repo().join("proto/hod/v1/event.proto")).unwrap();
    let event = proto
        .split("message Event {")
        .nth(1)
        .and_then(|m| m.split("\n}").next())
        .unwrap();
    let fields: Vec<&str> = event
        .lines()
        .map(str::trim)
        .filter(|l| !l.starts_with("//") && l.ends_with(';') && l.contains(" = "))
        .filter_map(|l| l.split(" = ").next()?.split_whitespace().last())
        .collect();
    assert!(fields.len() > 10, "{fields:?}");
    let mut missing: Vec<String> = fields
        .iter()
        .map(|f| format!("`event.{f}`"))
        .filter(|f| !guide.contains(f.as_str()))
        .collect();
    missing.extend(
        hod_pipeline::BUILTIN_ENV
            .iter()
            .map(|v| format!("`{v}`"))
            .filter(|v| !guide.contains(v.as_str())),
    );
    assert!(missing.is_empty(), "missing from {PAGE}: {missing:?}");
}

/// `hod schema pipeline` prints the schema hod-pipeline tests, as JSON.
#[test]
fn schema_prints_the_pipeline_schema() {
    let out = hod(&["schema", "pipeline"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), hod_pipeline::PIPELINE_SCHEMA);
    let schema: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(schema["title"], "Hod pipeline");
}

/// `hod schema jobs` prints the group files' schema.
#[test]
fn schema_prints_the_group_file_schema() {
    let out = hod(&["schema", "jobs"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), hod_pipeline::JOBS_SCHEMA);
}

#[test]
fn validate_reports_problems() {
    let f = temp_file(
        "bad.yaml",
        "version: 0\non: [push]\njobs:\n  a:\n    steps:\n      - rnu: make\n",
    );
    let out = hod(&["validate", "--file", &f]);
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains(&format!(
            "{f}:6:9: job a: step 1: unknown key \"rnu\" (did you mean \"run\"?)"
        )),
        "{err}"
    );
    assert!(err.ends_with("2 problems\n"), "{err}");
}

#[test]
fn plan_tag() {
    let out = hod(&["plan", "--event", "tag", "--ref", "v1.0.0"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    assert!(s.contains("trigger: on.push.tags matches \"v*\""), "{s}");
    assert!(
        s.lines()
            .any(|l| l.trim_start().starts_with("version ") && l.ends_with("= \"1.0.0\"")),
        "{s}"
    );
    assert!(s.contains("✓ dist"), "{s}");
}

#[test]
fn plan_tag_needs_ref() {
    let out = hod(&["plan", "--event", "tag"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--event tag needs --ref"));
}

#[test]
fn plan_event_file() {
    let f = temp_file(
        "event.json",
        r#"{"type": "pull_request", "ref": "refs/pull/3/head", "sha": "0123456789",
            "changedFiles": ["proto/hod/v1/pipeline.proto"], "pullRequest": {"number": "3", "baseBranch": "master"}}"#,
    );
    let out = hod(&["plan", "--event-file", &f]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    assert!(
        s.lines()
            .any(|l| l.trim_start().starts_with("protos_changed ") && l.ends_with("= true")),
        "{s}"
    );
    assert!(s.contains("✓ buf breaking"), "{s}");
}

#[test]
fn plan_expand_shows_what_cache_presets_become() {
    let f = temp_file(
        "caches.yaml",
        "version: 0\non: [push]\njobs:\n  a:\n    cache: [rust, {paths: [node_modules], key_files: [package-lock.json]}]\n    steps: [{run: x}]\n",
    );
    let plain = text(&hod(&["plan", "--file", &f]).stdout);
    assert!(plain.contains("a  cache rust, node_modules"), "{plain}");
    assert!(!plain.contains("key_files"), "{plain}");
    let out = hod(&["plan", "--file", &f, "--expand"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let s = text(&out.stdout);
    assert!(
        s.contains("cache rust (hod/presets/cache/rust@builtin)"),
        "{s}"
    );
    assert!(
        s.contains("paths:     ${CARGO_HOME:-$HOME/.cargo}/registry/index"),
        "{s}"
    );
    assert!(s.contains("key_files: **/Cargo.lock"), "{s}");
    assert!(s.contains("key_files: package-lock.json"), "{s}");
}

#[test]
fn validate_prints_ir_json() {
    let out = hod(&["validate", "-o", "json"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let ir: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(ir["sourcePath"], ".hod/pipeline.yaml");
    // Hod's own pipeline: its jobs come and go, `test` stays.
    let jobs = ir["jobs"].as_array().unwrap();
    assert!(jobs.iter().any(|j| j["name"] == "test"), "{jobs:#?}");
    assert_eq!(ir["vars"][0]["expr"]["resultType"], "bool");
}

/// Server options are on the commands that talk to a server only: a local
/// command refuses them instead of ignoring them.
#[test]
fn local_commands_take_no_server_options() {
    for args in [
        &["validate", "--server", "https://ci.example.com"][..],
        &["plan", "--org", "acme"],
        &["completion", "bash", "--insecure-http"],
    ] {
        let out = hod(args);
        assert_eq!(out.status.code(), Some(2), "{args:?}");
        assert!(
            text(&out.stderr).contains("unexpected argument"),
            "{}",
            text(&out.stderr)
        );
    }
}

/// `hod run` is the server's runs; the local run is `hod local run`, and
/// both a bare `hod run` and a local run's flags point there.
#[test]
fn run_points_to_local_run() {
    let out = hod(&["run"]);
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(err.contains("Usage: hod run"), "{err}");
    assert!(err.contains("hod local run"), "{err}");

    let out = hod(&["run", "--job", "test"]);
    assert_eq!(out.status.code(), Some(2));
    let err = text(&out.stderr);
    assert!(err.contains("unexpected argument '--job'"), "{err}");
    assert!(
        err.contains("tip: to run the pipeline on this machine, use hod local run"),
        "{err}"
    );

    let out = hod(&["run", "lst"]);
    assert!(text(&out.stderr).contains("hod local run"));
    let out = hod(&["validate", "--job", "test"]);
    assert!(!text(&out.stderr).contains("hod local run"));
}

#[test]
fn missing_file() {
    let out = hod(&["validate", "--file", "nope.yaml"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).starts_with("hod: nope.yaml:"));
}

/// A pipeline in its own directory (not a git repository), run with its own cache.
fn run_pipeline(name: &str, pipeline: &str, extra: &[&str]) -> Output {
    run_pipeline_with_env(name, pipeline, extra, &[])
}

/// [`run_pipeline`] with extra environment variables.
fn run_pipeline_with_env(
    name: &str,
    pipeline: &str,
    extra: &[&str],
    envs: &[(&str, &str)],
) -> Output {
    let dir = crate::tmp(&format!("run-{name}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(".hod")).unwrap();
    std::fs::write(dir.join("input.txt"), "data\n").unwrap();
    std::fs::write(dir.join(".hod/pipeline.yaml"), pipeline).unwrap();
    let file = dir.join(".hod/pipeline.yaml");
    let mut args = vec!["local", "run", "--file", file.to_str().unwrap()];
    args.extend_from_slice(extra);
    crate::hod_cmd()
        .args(&args)
        .env("HOD_CACHE_DIR", dir.join("cache"))
        .env("NO_COLOR", "1")
        .envs(envs.iter().copied())
        .current_dir(&dir)
        .output()
        .unwrap()
}

#[test]
fn run_succeeds_and_uses_the_cache() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps:\n      - run: cat input.txt\n        cache:\n          inputs: [input.txt]\n";
    let out = run_pipeline("ok", pipeline, &[]);
    let s = text(&out.stdout);
    assert!(out.status.success(), "{s}\n{}", text(&out.stderr));
    assert!(s.contains("a │ data"), "{s}");
    assert!(s.contains("✓ a  success"), "{s}");
    let again = run_pipeline_again("ok", &[]);
    assert!(
        text(&again.stdout).contains("(cached)"),
        "{}",
        text(&again.stdout)
    );
}

/// Runs the pipeline from `run_pipeline` again, keeping its cache.
fn run_pipeline_again(name: &str, extra: &[&str]) -> Output {
    let dir = crate::tmp(&format!("run-{name}"));
    let file = dir.join(".hod/pipeline.yaml");
    let mut args = vec!["local", "run", "--file", file.to_str().unwrap()];
    args.extend_from_slice(extra);
    crate::hod_cmd()
        .args(&args)
        .env("HOD_CACHE_DIR", dir.join("cache"))
        .env("NO_COLOR", "1")
        .current_dir(&dir)
        .output()
        .unwrap()
}

#[test]
fn run_failure_exits_1_with_summary() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps: [{run: exit 4}]\n  b:\n    needs: [a]\n    image: alpine:3.22\n    steps: [{run: 'true'}]\n";
    let out = run_pipeline("fail", pipeline, &[]);
    assert_eq!(out.status.code(), Some(1));
    let s = text(&out.stdout);
    assert!(s.contains("✗ a  failure   "), "{s}");
    assert!(s.contains("step 1 (exit 4) failed with exit code 4"), "{s}");
    assert!(
        s.contains("– b  skipped   needs a, which ended with failure"),
        "{s}"
    );
}

#[test]
fn run_copies_outputs_out() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let pipeline = "version: 0\non: [push]\njobs:\n  build:\n    image: alpine:3.22\n    steps:\n      - run: mkdir -p dist && cp input.txt dist/app\n        files: [dist/]\n  check:\n    image: alpine:3.22\n    steps: [{run: 'true'}]\n";
    let dir = crate::tmp("run-outputs-out");
    let _ = std::fs::remove_dir_all(&dir);
    let out = run_pipeline("outputs", pipeline, &["--files", "../run-outputs-out"]);
    let s = text(&out.stdout);
    assert!(out.status.success(), "{s}\n{}", text(&out.stderr));
    assert!(s.contains("files: ../run-outputs-out"), "{s}");
    assert_eq!(
        std::fs::read_to_string(dir.join("build/dist/app")).unwrap(),
        "data\n"
    );
    assert!(
        !dir.join("check").exists(),
        "jobs without outputs get no directory"
    );
}

/// `--files` inside the project could replace the user's own directories
/// (a job named `docs`), unless git ignores it.
#[test]
fn run_refuses_outputs_inside_the_project() {
    let pipeline = "version: 0\non: [push]\njobs:\n  docs:\n    image: alpine:3.22\n    steps: [{run: 'true'}]\n";
    for dir in [".", "out", "sub/../out"] {
        let out = run_pipeline("outputs-inside", pipeline, &["--files", dir]);
        assert_eq!(out.status.code(), Some(1), "{dir}");
        let err = text(&out.stderr);
        assert!(err.contains("is inside the project"), "{dir}: {err}");
    }

    // In a git repository, a directory .gitignore ignores is fine.
    let root = crate::tmp("run-outputs-ignored");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join(".hod")).unwrap();
    std::fs::write(root.join(".hod/pipeline.yaml"), pipeline).unwrap();
    std::fs::write(root.join(".gitignore"), "out/\n").unwrap();
    let git = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(git.success());
    let run = |dir: &str| {
        crate::hod_cmd()
            .args(["local", "run", "--job", "nope", "--files", dir])
            .env("HOD_CACHE_DIR", root.join("cache"))
            .current_dir(&root)
            .output()
            .unwrap()
    };
    let err = text(&run("out").stderr);
    assert!(!err.contains("is inside the project"), "{err}");
    let err = text(&run("docs").stderr);
    assert!(err.contains("is inside the project"), "{err}");
}

#[test]
fn run_unknown_job() {
    let out = run_pipeline(
        "unknown",
        "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps: [{run: 'true'}]\n",
        &["--job", "nope"],
    );
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(
        err.contains("no job \"nope\" (jobs: a)") || err.contains("Docker isn't available"),
        "{err}"
    );
}

#[test]
fn run_passes_secrets_from_env_file_and_cmd_and_masks_them() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    secrets: [FROM_ENV, FROM_FILE, FROM_CMD]\n    steps:\n      - run: cd \"$HOD_SECRETS\" && for f in FROM_ENV FROM_FILE FROM_CMD; do echo \"$f=$(cat $f)\"; done\n";
    let file = crate::tmp("run-secrets-file");
    std::fs::write(&file, "file-value-1234\n").unwrap();
    let from_file = format!("FROM_FILE=file:{}", file.display());
    let out = run_pipeline_with_env(
        "secrets",
        pipeline,
        &[
            "--secret",
            "FROM_ENV=env:HOD_T_SECRET",
            "--secret",
            &from_file,
            "--secret",
            "FROM_CMD=cmd:echo cmd-value-1234",
            "--secret",
            "NOT_GRANTED=cmd:echo never-run >&2; exit 3",
        ],
        &[("HOD_T_SECRET", "env-value-1234")],
    );
    let (s, err) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{s}\n{err}");
    for name in ["FROM_ENV", "FROM_FILE", "FROM_CMD"] {
        assert!(s.contains(&format!("a │ {name}=***")), "{s}");
    }
    assert!(!s.contains("value-1234"), "{s}");
    assert!(
        err.contains("--secret NOT_GRANTED isn't granted to any step that runs; ignored"),
        "{err}"
    );
    assert!(
        !err.contains("never-run"),
        "an unused source isn't read: {err}"
    );
}

#[test]
fn run_gives_steps_identity_from_a_command_and_masks_it() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps:\n      - run: echo \"token $(cat \"$HOD_IDENTITY_TOKEN_FILE\")\" && ls /run/hod/identity\n        identity: [{name: aws, audience: sts.amazonaws.com}]\n";
    let out = run_pipeline(
        "identity",
        pipeline,
        &["--identity", "aws=cmd:echo local-token-0123456789"],
    );
    let (s, err) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{s}\n{err}");
    assert!(s.contains("a │ token ***") && s.contains("a │ aws"), "{s}");
    assert!(!s.contains("local-token"), "{s}");

    // Without one, nothing signs tokens locally: the run doesn't start.
    let out = run_pipeline("no-identity", pipeline, &[]);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("steps are granted identity aws") && err.contains("--identity aws=cmd:"),
        "{err}"
    );
}

#[test]
fn run_without_a_granted_secret_fails_before_it_starts() {
    let pipeline = "version: 0\non: [push]\njobs:\n  a:\n    image: alpine:3.22\n    steps:\n      - run: echo ran\n        secrets: [NPM_TOKEN]\n";
    let out = run_pipeline("no-secret", pipeline, &[]);
    let err = text(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{err}");
    assert!(
        err.contains("no value for NPM_TOKEN: say where each comes from, such as --secret NPM_TOKEN=env:NPM_TOKEN"),
        "{err}"
    );
    assert!(!text(&out.stdout).contains("ran"));
}

/// `hod component init` writes a component whose example passes `hod
/// component test`; a wrong expectation fails it, naming what differs.
#[test]
fn component_init_then_test() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let dir = crate::tmp("component");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let mut cmd = crate::hod_cmd();
        cmd.args(args)
            .env("HOD_CACHE_DIR", dir.join("cache"))
            .env("NO_COLOR", "1")
            .current_dir(&dir);
        if let Ok(n) = std::env::var("HOD_DOCKER_NETWORK") {
            cmd.args(["--network", &n]);
        }
        cmd.output().unwrap()
    };
    let out = crate::hod_cmd()
        .args(["component", "init", "hello"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let out = run(&["component", "test", "hello", "--image", "alpine:3.22"]);
    let s = text(&out.stdout);
    assert!(out.status.success(), "{s}\n{}", text(&out.stderr));
    assert!(s.contains("example-1: ok"), "{s}");

    let manifest = dir.join("hello/component.yaml");
    let m = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(&manifest, m.replace("message: hi world", "message: bye")).unwrap();
    let out = run(&["component", "test", "hello", "--image", "alpine:3.22"]);
    let s = text(&out.stdout);
    assert!(!out.status.success(), "{s}");
    assert!(
        s.contains(r#"example-1: output message: expected "bye", got "hi world""#),
        "{s}"
    );
}

#[test]
fn component_publish_pins_signs_and_refuses_a_second_publish() {
    let Some(host) = hod_oci::testing::zot() else {
        return;
    };
    let dir = crate::tmp("publish");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let key = hod_oci::SigningKey::generate().unwrap();
    std::fs::write(dir.join("key.pem"), &key).unwrap();
    let out = crate::hod_cmd()
        .args(["component", "init", "notify", "--runs", "container"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    // The image is pinned through the registry: use one the test registry has.
    let manifest = dir.join("notify/component.yaml");
    let m = std::fs::read_to_string(&manifest).unwrap();
    let image = format!("{}/library/alpine:3.22", hod_oci::testing::DISTRIBUTION);
    std::fs::write(
        &manifest,
        m.replace("image: alpine:3.22", &format!("image: {image}")),
    )
    .unwrap();

    let repo = format!("{host}/{}", hod_oci::testing::unique("notify"));
    let publish = |extra: &[&str]| {
        crate::hod_cmd()
            .args([
                "component",
                "publish",
                "notify",
                "--to",
                &format!("{repo}:1.0.0"),
            ])
            .args(extra)
            .env("DOCKER_CONFIG", dir.join("no-docker"))
            .current_dir(&dir)
            .output()
            .unwrap()
    };
    let out = publish(&["--key", "key.pem"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let printed = text(&out.stdout);
    let digest = printed.trim().rsplit_once('@').unwrap().1.to_owned();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let reg = hod_oci::Registry::new(hod_oci::Auths::anonymous());
    let artifact = rt.block_on(reg.pull(&repo, &digest)).unwrap();
    let config = String::from_utf8(artifact.config).unwrap();
    assert!(
        config.contains(&format!("image: {image}@sha256:")),
        "{config}"
    );
    let bundles = rt.block_on(reg.bundles(&repo, &digest)).unwrap();
    let signer = hod_oci::Signer::key(
        "test",
        &hod_oci::SigningKey::from_pem(&key)
            .unwrap()
            .public_pem()
            .unwrap(),
    )
    .unwrap();
    let trust = hod_oci::Trust::production().unwrap();
    assert!(trust.verify(&bundles[0], &digest, &[signer]).is_ok());

    let out = publish(&["--no-sign"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("already exists"),
        "{}",
        text(&out.stderr)
    );
}

/// The first-party components' examples that need no network
/// (components/README.md); install-release and setup-go download releases,
/// and aws-credentials needs a server's identity.
#[test]
fn first_party_component_examples_pass() {
    if !hod_executor::Docker::available_for_tests() {
        return;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../components");
    for (c, secret) in [
        ("npm-auth", "NPM_TOKEN=cmd:echo npm_dummy_token"),
        ("oci-login", "OCI_PASSWORD=cmd:echo dummy-password"),
        ("maven-settings", "MAVEN_PASSWORD=cmd:echo dummy-password"),
        ("slack-notify", "SLACK_TOKEN=cmd:echo xoxb-dummy-token"),
    ] {
        let mut cmd = crate::hod_cmd();
        cmd.args(["component", "test"])
            .arg(root.join(c))
            .args(["--secret", secret])
            .env("NO_COLOR", "1");
        if let Ok(n) = std::env::var("HOD_DOCKER_NETWORK") {
            cmd.args(["--network", &n]);
        }
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{c}: {}{}",
            text(&out.stdout),
            text(&out.stderr)
        );
    }
}

/// `hod github setup` puts the org in the App's webhook URL: with none
/// given, saved or learnable from the server, it asks for one instead of
/// guessing `default`, whose URL would answer every delivery 404 (bug
/// sweep 2026-11-29, #24).
#[test]
fn github_setup_asks_for_the_org_it_cant_work_out() {
    let out = crate::hod_cmd()
        .args([
            "github",
            "setup",
            "--no-browser",
            "--server",
            "http://127.0.0.1:9",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Pass --org"), "{err}");
}
