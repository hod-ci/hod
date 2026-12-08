use super::*;

fn added(forge: Option<(&str, &str)>, created: bool) -> CreatedProject {
    CreatedProject {
        project: Project {
            name: "app".into(),
            repo_url: "https://forge.example.com/acme/app.git".into(),
            default_branch: "main".into(),
            public: false,
            forge: forge.map(|(kind, repo)| hod_api::ProjectForge {
                kind: kind.into(),
                repo: repo.into(),
                repo_id: "7".into(),
            }),
            connected: true,
            disconnected_reason: None,
            disconnected_at: None,
            history: None,
            slowest_job: None,
            my_role: None,
        },
        created,
        install_url: None,
        webhook_url: forge
            .filter(|(kind, _)| *kind != "github")
            .map(|(kind, _)| format!("{SERVER}/api/v1/orgs/acme/webhooks/{kind}")),
    }
}

const PAGE: &str = "https://hod.example.com/acme/app";
const SERVER: &str = "https://hod.example.com";

#[test]
fn github_needs_only_secrets_and_the_pipeline() {
    insta::assert_snapshot!(shown(&added(Some(("github", "acme/app")), true), PAGE));
}

#[test]
fn forgejo_and_gitlab_need_a_webhook() {
    let forgejo = shown(&added(Some(("forgejo", "acme/app")), true), PAGE);
    insta::assert_snapshot!(forgejo);
    let gitlab = shown(&added(Some(("gitlab", "acme/app")), false), PAGE);
    assert!(gitlab.starts_with("Project app exists already"), "{gitlab}");
    assert!(
        gitlab.contains("https://hod.example.com/api/v1/orgs/acme/webhooks/gitlab"),
        "{gitlab}"
    );
    assert!(gitlab.contains("push, tag push, merge request"), "{gitlab}");
}

#[test]
fn a_public_github_repository_without_the_app_needs_it() {
    let mut a = added(Some(("github", "acme/app")), true);
    a.install_url = Some("https://github.com/apps/hod/installations/new".into());
    let out = shown(&a, PAGE);
    assert!(
        out.contains("Next: install the Hod GitHub App on acme/app")
            && out.contains("\n  https://github.com/apps/hod/installations/new\n"),
        "{out}"
    );
}

#[test]
fn a_repository_on_no_forge_runs_by_hand() {
    let out = shown(&added(None, true), PAGE);
    assert!(
        out.contains("hod run trigger --repo https://forge.example.com/acme/app.git"),
        "{out}"
    );
}

#[test]
fn the_install_link_names_the_repository() {
    insta::assert_snapshot!(not_installed(
        "https://github.com/hod-ci/other.git",
        "https://github.com/apps/hod-ci/installations/new"
    ));
}
