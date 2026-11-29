//! Compiling `guards:` (docs/design/components.md, section 10).

use kiln_cel::Checker;
use kiln_pipeline::{MapFiles, Pipeline, compile_with_files};

const GUARD: &str = r#"name: guard
runs: container
image: guard:1
entrypoint: /guard
lifetime: job
inputs: {mode: {type: string, default: audit}, allow: {type: list(string), default: []}}
needs: {gateway: true}
"#;

const TOOL: &str =
    "name: tool\nruns: container\nimage: tool:1\nentrypoint: /tool\nneeds: {network: [a.test]}\n";

fn files(extra: &[(&str, &str)]) -> MapFiles {
    let mut f = MapFiles::default();
    f.insert(".kiln/components/guard/component.yaml", GUARD, false);
    f.insert(".kiln/components/tool/component.yaml", TOOL, false);
    for (p, c) in extra {
        f.insert(p, *c, false);
    }
    f
}

fn compile(jobs: &str, extra: &[(&str, &str)]) -> Result<Pipeline, String> {
    let src = format!("version: 0\non: [push]\njobs:\n{jobs}");
    compile_with_files(
        ".kiln/pipeline.yaml",
        &src,
        &files(extra),
        &mut Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap(),
    )
    .map_err(|d| d.to_string())
}

#[test]
fn a_guard_compiles_into_the_job() {
    let p = compile(
        "  a:\n    guards: [{uses: ./.kiln/components/guard, with: {mode: block, allow: [b.test]}}]\n    steps: [{uses: ./.kiln/components/tool}]\n",
        &[],
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let g = &p.ir.jobs[0].guards[0];
    let c = g.component.as_option().unwrap();
    assert!(c.gateway);
    assert_eq!(c.lifetime, "job");
    assert_eq!(c.origin, "./.kiln/components/guard");
    assert!(g.with.contains_key("mode") && g.with.contains_key("allow"));
}

/// A case: its name, the pipeline's jobs, extra files, what the error says.
type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)], &'a str);

#[test]
fn guard_errors() {
    let cases: &[Case] = &[
        (
            "a guard as a step",
            "  a:\n    steps: [{uses: ./.kiln/components/guard}]\n",
            &[],
            "is a guard, which runs for the whole job: list it in the job's guards:",
        ),
        (
            "a step component as a guard",
            "  a:\n    guards: [{uses: ./.kiln/components/tool}]\n    steps: [{run: x}]\n",
            &[],
            "isn't a guard: a guard's component.yaml has lifetime: job",
        ),
        (
            "two gateways",
            "  a:\n    guards: [{uses: ./.kiln/components/guard}, {uses: ./.kiln/components/guard2}]\n    steps: [{run: x}]\n",
            &[(".kiln/components/guard2/component.yaml", GUARD)],
            "are both gateways; a job has one way out",
        ),
        (
            "a guard that isn't a gateway",
            "  a:\n    guards: [{uses: ./.kiln/components/watch}]\n    steps: [{run: x}]\n",
            &[(
                ".kiln/components/watch/component.yaml",
                "name: w\nimage: w:1\nentrypoint: /w\nlifetime: job\n",
            )],
            "only guards that are the job's gateway",
        ),
        (
            "lifetime on runs: job",
            "  a:\n    steps: [{uses: ./.kiln/components/bad}]\n",
            &[
                (
                    ".kiln/components/bad/component.yaml",
                    "name: b\nruns: job\nentrypoint: run.sh\nshell: sh\nlifetime: job\n",
                ),
                (".kiln/components/bad/run.sh", "true\n"),
            ],
            "lifetime: job is for guards, which run in a container of their own",
        ),
        (
            "a gateway that isn't a guard",
            "  a:\n    steps: [{uses: ./.kiln/components/bad}]\n",
            &[(
                ".kiln/components/bad/component.yaml",
                "name: b\nimage: b:1\nentrypoint: /b\nneeds: {gateway: true}\n",
            )],
            "only a guard (lifetime: job) can be the job's gateway",
        ),
        (
            "a guard with outputs and secrets",
            "  a:\n    guards: [{uses: ./.kiln/components/bad}]\n    steps: [{run: x}]\n",
            &[(
                ".kiln/components/bad/component.yaml",
                "name: b\nimage: b:1\nentrypoint: /b\nlifetime: job\nneeds: {gateway: true, secrets: [S]}\noutputs: {x: string}\n",
            )],
            "outputs: a guard (lifetime: job) runs beside the steps",
        ),
    ];
    for (name, jobs, extra, want) in cases {
        let Err(e) = compile(jobs, extra) else {
            panic!("{name}: compiled");
        };
        assert!(e.contains(want), "{name}: missing {want:?} in:\n{e}");
    }
}

#[test]
fn outputs_read_through_a_guards_with_are_sent() {
    let p = compile(
        "  plan:\n    steps: [{run: x, outputs: {host: string}}]\n  a:\n    needs: [plan]\n    guards: [{uses: ./.kiln/components/guard, with: {mode: '${{ jobs.plan.outputs.host }}'}}]\n    steps: [{uses: ./.kiln/components/tool}]\n",
        &[],
    )
    .unwrap_or_else(|d| panic!("{d}"));
    let a = p.ir.jobs.iter().find(|j| j.name == "a").unwrap();
    assert_eq!(
        p.outputs_read(a),
        [("plan".to_string(), "host".to_string())]
    );
}
