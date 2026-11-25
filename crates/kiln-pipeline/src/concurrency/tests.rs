use super::*;

fn pipeline(src: &str) -> Pipeline {
    let mut checker = kiln_cel::Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap();
    crate::compile("p.yaml", src, &mut checker).unwrap_or_else(|d| panic!("{d}"))
}

fn pull_request(number: i64) -> ir::Event {
    ir::Event {
        r#type: "pull_request".into(),
        branch: "feature".into(),
        pull_request: buffa::MessageField::some(ir::PullRequest {
            number,
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn push(branch: &str) -> ir::Event {
    ir::Event {
        r#type: "push".into(),
        branch: branch.into(),
        ..Default::default()
    }
}

const JOBS: &str = "jobs:\n  a:\n    steps: [{run: 'true'}]\n";

#[test]
fn pull_requests_get_a_built_in_group() {
    let p = pipeline(&format!("version: 0\non: {{pull_request: {{}}}}\n{JOBS}"));
    let vars = p.eval_vars(&pull_request(7)).unwrap();
    let g = p
        .run_group(&pull_request(7), &vars, "web")
        .unwrap()
        .unwrap();
    assert_eq!(g.name, "pr:web:7");
    assert_eq!(g.policy, Policy::CancelOther);
    assert!(g.builtin);
    assert_eq!(p.run_group(&push("main"), &vars, "web").unwrap(), None);
}

#[test]
fn the_pipelines_group_replaces_the_built_in_one() {
    let p = pipeline(&format!(
        "version: 0\non: {{push: {{}}, pull_request: {{}}}}\nconcurrency: {{group: 'ci-${{{{ event.branch }}}}', policy: buffer_one}}\n{JOBS}"
    ));
    let vars = p.eval_vars(&push("main")).unwrap();
    let g = p.run_group(&push("main"), &vars, "web").unwrap().unwrap();
    assert_eq!(
        g,
        Group {
            name: "ci-main".into(),
            policy: Policy::BufferOne,
            builtin: false
        }
    );
    let g = p
        .run_group(&pull_request(7), &vars, "web")
        .unwrap()
        .unwrap();
    assert_eq!(g.name, "ci-feature");

    let p = pipeline(&format!(
        "version: 0\non: {{pull_request: {{}}}}\nconcurrency: {{policy: allow}}\n{JOBS}"
    ));
    assert_eq!(p.run_group(&pull_request(7), &vars, "web").unwrap(), None);
}

#[test]
fn job_groups_read_their_matrix() {
    let p = pipeline(
        "version: 0\non: {push: {}}\njobs:\n  deploy:\n    matrix: {env: [staging, prod]}\n    concurrency: {group: 'deploy-${{ matrix.env }}'}\n    steps: [{run: 'true'}]\n  b:\n    steps: [{run: 'true'}]\n",
    );
    let ev = push("main");
    let vars = p.eval_vars(&ev).unwrap();
    let groups: Vec<_> =
        p.ir.jobs
            .iter()
            .map(|j| {
                p.job_group(j, &ev, &vars)
                    .unwrap()
                    .map(|g| (g.name, g.policy))
            })
            .collect();
    assert_eq!(
        groups,
        [
            None,
            Some(("deploy-staging".into(), Policy::BufferAll)),
            Some(("deploy-prod".into(), Policy::BufferAll)),
        ]
    );
}

#[test]
fn an_empty_group_name_is_an_error() {
    let p = pipeline(&format!(
        "version: 0\non: {{push: {{}}}}\nconcurrency: {{group: '${{{{ event.tag }}}}'}}\n{JOBS}"
    ));
    let ev = push("main");
    let vars = p.eval_vars(&ev).unwrap();
    let err = p.run_group(&ev, &vars, "web").unwrap_err();
    assert!(err.message.contains("empty"), "{err}");
}
