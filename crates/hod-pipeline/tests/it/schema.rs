//! The JSON Schema for pipeline files (schema/pipeline.json) against the
//! compiler: it accepts the same keys, the pipelines Hod and its docs use,
//! and refuses near-misses the compiler refuses.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use hod_cel::Checker;
use hod_pipeline::keys;
use serde_json::Value;
use yaml_rust2::{Yaml, YamlLoader};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn schema() -> Value {
    serde_json::from_str(hod_pipeline::PIPELINE_SCHEMA).expect("schema/pipeline.json is JSON")
}

fn validator() -> jsonschema::Validator {
    jsonschema::draft7::new(&schema()).expect("schema compiles")
}

fn jobs_schema() -> Value {
    serde_json::from_str(hod_pipeline::JOBS_SCHEMA).expect("schema/jobs.json is JSON")
}

/// The group-file schema's problems with `src`, one line each.
fn group_file_problems(src: &str) -> Vec<String> {
    let v = jsonschema::draft7::new(&jobs_schema()).expect("schema compiles");
    let instance = parse(src);
    v.iter_errors(&instance)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect()
}

/// YAML as an editor's language server reads it (YAML 1.2 core types).
fn json(y: &Yaml) -> Value {
    match y {
        Yaml::Real(s) => s
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| Value::String(s.clone()), Value::Number),
        Yaml::Integer(i) => Value::from(*i),
        Yaml::String(s) => Value::String(s.clone()),
        Yaml::Boolean(b) => Value::Bool(*b),
        Yaml::Array(a) => Value::Array(a.iter().map(json).collect()),
        Yaml::Hash(h) => Value::Object(
            h.iter()
                .map(|(k, v)| {
                    let key = match k {
                        Yaml::String(s) | Yaml::Real(s) => s.clone(),
                        Yaml::Integer(i) => i.to_string(),
                        Yaml::Boolean(b) => b.to_string(),
                        other => panic!("key {other:?}"),
                    };
                    (key, json(v))
                })
                .collect(),
        ),
        Yaml::Null => Value::Null,
        other => panic!("unexpected YAML {other:?}"),
    }
}

fn parse(src: &str) -> Value {
    let docs = YamlLoader::load_from_str(src).expect("YAML");
    json(&docs[0])
}

/// The schema's problems with `src`, one line each.
fn problems(src: &str) -> Vec<String> {
    let v = validator();
    let instance = parse(src);
    v.iter_errors(&instance)
        .map(|e| format!("{}: {e}", e.instance_path()))
        .collect()
}

#[test]
fn the_schema_is_valid_draft_07() {
    let s = schema();
    assert_eq!(s["$schema"], "http://json-schema.org/draft-07/schema#");
    jsonschema::meta::validate(&s).expect("a valid schema");
}

/// SchemaStore's catalog and editors fetch the schemas from these URLs
/// (design/docs-site.md): they never move.
#[test]
fn the_schemas_name_their_hosted_urls() {
    assert_eq!(schema()["$id"], "https://docs.hod.sh/schema/pipeline.json");
    assert_eq!(jobs_schema()["$id"], "https://docs.hod.sh/schema/jobs.json");
}

fn props(v: &Value) -> BTreeSet<String> {
    v["properties"]
        .as_object()
        .unwrap_or_else(|| panic!("no properties in {v}"))
        .keys()
        .cloned()
        .collect()
}

fn set(list: &[&str]) -> BTreeSet<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn enum_of(v: &Value) -> BTreeSet<String> {
    v["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("no enum in {v}"))
        .iter()
        .map(|e| e.as_str().unwrap().to_owned())
        .collect()
}

/// Each mapping in the schema has exactly the keys the compiler accepts,
/// and none of the keys it refuses as not supported yet.
#[test]
fn the_schema_has_the_compilers_keys() {
    let s = schema();
    let d = &s["definitions"];
    let cases: &[(&str, &Value, &[&str], &[&str])] = &[
        ("pipeline", &s, keys::TOP_KEYS, keys::TOP_FUTURE),
        ("on", &d["on"], keys::TRIGGER_KEYS, keys::TRIGGER_FUTURE),
        ("push", &d["push"], keys::PUSH_KEYS, keys::PUSH_FUTURE),
        (
            "pull_request",
            &d["pull_request"],
            keys::PULL_REQUEST_KEYS,
            keys::PULL_REQUEST_FUTURE,
        ),
        ("job", &d["job"], keys::JOB_KEYS, keys::JOB_FUTURE),
        ("template_job", &d["template_job"], keys::CALLER_KEYS, &[]),
        ("group_job", &d["group_job"], keys::GROUP_KEYS, &[]),
        ("step", &d["step"], keys::STEP_KEYS, keys::STEP_FUTURE),
        (
            "concurrency",
            &d["concurrency"],
            keys::CONCURRENCY_KEYS,
            &[],
        ),
        ("retry_rule", &d["retry_rule"], keys::RETRY_KEYS, &[]),
        (
            "allow_failure_codes",
            &d["allow_failure_codes"],
            keys::ALLOW_FAILURE_KEYS,
            &[],
        ),
        ("service", &d["service"], keys::SERVICE_KEYS, &[]),
        ("ready", &d["ready"], keys::READY_KEYS, &[]),
        (
            "cache_entry",
            &d["cache_entry"],
            keys::CACHE_ENTRY_KEYS,
            &[],
        ),
        ("step_cache", &d["step_cache"], keys::STEP_CACHE_KEYS, &[]),
        ("secret_grant", &d["secret_grant"], keys::SECRET_KEYS, &[]),
        (
            "identity_grant",
            &d["identity_grant"],
            keys::IDENTITY_KEYS,
            &[],
        ),
        ("guard", &d["guard"], keys::GUARD_KEYS, &[]),
    ];
    for (name, def, accepted, future) in cases {
        assert_eq!(
            props(def),
            set(accepted),
            "{name}: keys differ from the compiler's"
        );
        assert_eq!(
            def["additionalProperties"], false,
            "{name}: other keys must be refused"
        );
        for f in *future {
            assert!(!props(def).contains(*f), "{name}: {f} isn't supported yet");
        }
    }
    let enums: &[(&str, &[&str])] = &[
        ("trigger", keys::TRIGGER_KEYS),
        ("concurrency_policy", keys::CONCURRENCY_POLICIES),
        ("retry_when", keys::RETRY_WHEN),
        ("output_type", keys::OUTPUT_TYPES),
    ];
    for (name, values) in enums {
        assert_eq!(enum_of(&d[*name]), set(values), "{name}: values differ");
    }
    assert_eq!(
        enum_of(&d["cache_preset"]),
        set(&hod_pipeline::presets::cache_presets()),
        "cache_preset: values differ from the built-in presets"
    );
}

/// schema/jobs.json is a group file's root over schema/pipeline.json's
/// definitions: a change to one is copied to the other.
#[test]
fn the_group_file_schema_shares_the_pipelines_definitions() {
    let jobs = jobs_schema();
    jsonschema::meta::validate(&jobs).expect("a valid schema");
    let mut want = schema()["definitions"].clone();
    for only_pipeline in ["template_job", "group_job", "group_file"] {
        want.as_object_mut().unwrap().remove(only_pipeline);
    }
    assert_eq!(
        jobs["definitions"], want,
        "schema/jobs.json's definitions differ from schema/pipeline.json's"
    );
    assert_eq!(props(&jobs), set(keys::GROUP_FILE_KEYS));
    assert_eq!(jobs["additionalProperties"], false);
    assert_eq!(
        jobs["properties"]["jobs"]["additionalProperties"]["$ref"],
        "#/definitions/job"
    );
}

/// Group files the compiler accepts pass; one with keys only a pipeline
/// or a caller takes fails.
#[test]
fn group_files_pass_and_near_misses_fail() {
    let mut files = vec![
        crate::groups::TEST.to_string(),
        crate::groups::LINT_RUST.to_string(),
        crate::groups::LINT_JS.to_string(),
    ];
    fn walk(dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            if path.is_dir() {
                walk(&path, out);
            } else {
                out.push(std::fs::read_to_string(path).unwrap());
            }
        }
    }
    let before = files.len();
    walk(&repo().join("docs/examples/groups/.hod/jobs"), &mut files);
    assert!(files.len() > before + 2, "the example's group files");
    for src in &files {
        let found = group_file_problems(src);
        assert!(found.is_empty(), "{src}\n{}", found.join("\n"));
    }
    for bad in [
        "version: 0\njobs:\n  a:\n    steps: [{run: x}]\n",
        "jobs:\n  a:\n    uses: ./t\n",
        "jobs:\n  a:\n    from: ./.hod/jobs/b.yaml\n",
        "jobs: {}\n",
    ] {
        assert!(!group_file_problems(bad).is_empty(), "accepted:\n{bad}");
    }
}

/// The `version: 0` pipelines in a Markdown file's ```yaml blocks.
fn markdown_pipelines(path: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(path).unwrap();
    text.split("```yaml\n")
        .skip(1)
        .filter_map(|b| b.split("```").next())
        .filter(|b| b.lines().any(|l| l == "version: 0"))
        .map(str::to_owned)
        .collect()
}

fn pages(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            pages(&path, out);
        } else if path.extension().is_some_and(|e| e == "md" || e == "mdx") {
            out.push(path);
        }
    }
}

/// Hod's own pipeline, the examples and every pipeline in the docs pass,
/// so an editor never flags a pipeline Hod runs.
#[test]
fn real_pipelines_pass() {
    let mut sources: Vec<(String, String)> = Vec::new();
    for file in [
        ".hod/pipeline.yaml",
        "docs/examples/hod-pipeline-outputs.yaml",
        "docs/examples/hod-pipeline-secrets.yaml",
        "docs/examples/groups/.hod/pipeline.yaml",
        "docs/examples/static-site.yaml",
        "ui/src/lib/starter-pipeline.yaml",
    ] {
        let src = std::fs::read_to_string(repo().join(file)).unwrap();
        sources.push((file.to_owned(), src));
    }
    let mut docs = vec![repo().join("README.md")];
    pages(&repo().join("docs/content"), &mut docs);
    for doc in &docs {
        for p in markdown_pipelines(doc) {
            sources.push((doc.display().to_string(), p));
        }
    }
    assert!(sources.len() > 20, "{} pipelines", sources.len());
    for (name, src) in &sources {
        let found = problems(src);
        assert!(found.is_empty(), "{name}:\n{src}\n{}", found.join("\n"));
    }
}

/// Spellings the compiler accepts that no example uses: an empty mapping
/// written as a bare key, and output types with spaces.
#[test]
fn compiler_shorthands_pass() {
    const BASE: &str = "version: 0\non: [push]\nvars:\njobs:\n  a:\n";
    let jobs = [
        "    env:\n    services:\n    steps:\n      - run: x\n        env:\n        outputs:\n",
        "    steps:\n      - run: x\n        outputs: {a: list( string ), b: ' int '}\n",
    ];
    let mut checker = Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    for job in jobs {
        let src = format!("{BASE}{job}");
        if let Err(d) = hod_pipeline::compile("p.yaml", &src, &mut checker) {
            panic!("the compiler refuses\n{src}\n{d}");
        }
        let found = problems(&src);
        assert!(found.is_empty(), "{src}\n{}", found.join("\n"));
    }
}

/// Mistakes the compiler refuses, which an editor should flag too.
#[test]
fn near_misses_fail() {
    const BASE: &str = "version: 0\non: [push]\njobs:\n  a:\n";
    let cases: &[(&str, &str)] = &[
        (
            "an unknown job key",
            "    imag: alpine\n    steps:\n      - run: x\n",
        ),
        (
            "a key not in v0",
            "    environment: prod\n    steps:\n      - run: x\n",
        ),
        (
            "run and uses together",
            "    steps:\n      - run: x\n        uses: ./c\n",
        ),
        ("neither run nor uses", "    steps:\n      - name: x\n"),
        (
            "too many retries",
            "    retry: 11\n    steps:\n      - run: x\n",
        ),
        (
            "a bad duration",
            "    timeout: 90\n    steps:\n      - run: x\n",
        ),
        (
            "a misspelt policy",
            "    concurrency: {group: g, policy: cancel_others}\n    steps:\n      - run: x\n",
        ),
        (
            "a steps splice",
            "    steps:\n      - steps: ${{ inputs.test }}\n",
        ),
        (
            "an output type",
            "    steps:\n      - run: x\n        outputs: {v: number}\n",
        ),
        (
            "an empty cache entry",
            "    cache: [{}]\n    steps:\n      - run: x\n",
        ),
        (
            "an empty secret env",
            "    secrets: [{name: A_KEY, env: \"\"}]\n    steps:\n      - run: x\n",
        ),
        ("no steps", "    image: alpine\n"),
        (
            "a template caller's job key",
            "    uses: ./t\n    image: alpine\n",
        ),
        (
            "a job key on a group",
            "    from: ./.hod/jobs/a.yaml\n    image: alpine\n",
        ),
        ("a group file outside .hod/jobs", "    from: ./ci/a.yaml\n"),
    ];
    let mut checker = Checker::new(hod_proto::DESCRIPTOR_SET).unwrap();
    for (what, job) in cases {
        let src = format!("{BASE}{job}");
        assert!(
            hod_pipeline::compile("p.yaml", &src, &mut checker).is_err(),
            "{what}: the compiler accepts it"
        );
        assert!(
            !problems(&src).is_empty(),
            "{what}: the schema accepts\n{src}"
        );
    }
    assert!(!problems("version: 1\non: [push]\njobs: {}\n").is_empty());
    assert!(
        !problems("version: 0\non: [schedule]\njobs:\n  a:\n    steps: [{run: x}]\n").is_empty()
    );
}

/// Every key in the schema is in the pipeline reference, in a code span
/// or as a YAML key in an example.
#[test]
fn the_reference_names_every_key() {
    let page = std::fs::read_to_string(repo().join("docs/content/reference/pipeline.md")).unwrap();
    let s = schema();
    let mut all = props(&s);
    for def in s["definitions"].as_object().unwrap().values() {
        if def.get("properties").is_some() {
            all.extend(props(def));
        }
    }
    let missing: Vec<&String> = all
        .iter()
        .filter(|k| {
            !page.contains(&format!("`{k}`"))
                && !page.contains(&format!(".{k}`"))
                && !page.contains(&format!("{{{k}"))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "not in reference/pipeline.md: {missing:?}"
    );
}
