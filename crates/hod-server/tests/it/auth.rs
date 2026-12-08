//! Who may do what through the API (design/auth.md): every route
//! refuses anonymous callers on a private project, roles give exactly what
//! hod_auth's table says, public projects can be read without signing in,
//! and changes go to the audit log. Skipped when no Postgres is available.

use hod_api::{AuditPage, OrgMemberList, ProjectList, RunPage, User};
use hod_auth::{
    Action, Denied, Grants, Principal, ProjectRole, Role, TokenRole, UserId, authorize,
};
use hod_server::testing::{GitRepo, TEST_TOKEN, TestOptions, TestServer};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use crate::sse::SseStream;

pub(crate) const PIPELINE: &str = r#"version: 0
on:
  push: {}
jobs:
  build:
    steps: [{run: make}]
"#;

/// A server with one project (one run) in org `acme`. Paths name it
/// `APP`; [`Setup::send`] puts its name in.
pub(crate) struct Setup {
    pub(crate) s: TestServer,
    pub(crate) c: reqwest::Client,
    pub(crate) repo: GitRepo,
    pub(crate) project: String,
}

impl Setup {
    pub(crate) async fn new() -> Option<Setup> {
        Setup::with(TestOptions {
            runner: TestServer::settings(),
            ..Default::default()
        })
        .await
    }

    /// [`Setup::new`] on a server started with `opts`.
    pub(crate) async fn with(opts: TestOptions) -> Option<Setup> {
        let s = TestServer::start_opts(opts).await?;
        let repo = GitRepo::new("auth", &[(".hod/pipeline.yaml", PIPELINE)]);
        let mut setup = Setup {
            s,
            c: hod_tls::client(),
            repo,
            project: String::new(),
        };
        let r = setup
            .send(
                Method::POST,
                "/orgs/acme/runs",
                &As::Admin,
                Some(setup.trigger_body()),
            )
            .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let run: hod_api::Run = r.json().await.unwrap();
        setup.project = run.project;
        Some(setup)
    }

    pub(crate) fn trigger_body(&self) -> Value {
        let sha = self.repo.git(&["rev-parse", "HEAD"]);
        json!({"repo_url": self.repo.url(), "sha": sha, "ref": "refs/heads/trunk"})
    }

    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        who: &As,
        body: Option<Value>,
    ) -> reqwest::Response {
        let mut r = self.c.request(
            method,
            format!(
                "{}/api/v1{}",
                self.s.url,
                path.replace("APP", &self.project)
            ),
        );
        r = match who {
            As::Admin => r.bearer_auth(TEST_TOKEN),
            As::Token(t) => r.bearer_auth(t),
            As::Session(cookie) => r
                .header("cookie", cookie)
                .header("sec-fetch-site", "same-origin"),
            As::Nobody => r,
        };
        if let Some(b) = body {
            r = r.json(&b);
        }
        r.send().await.unwrap()
    }

    /// A user with `role` in the org (none for `None`), signed in.
    pub(crate) async fn user(&self, name: &str, role: Option<&str>) -> (UserId, As) {
        let r = self
            .send(
                Method::POST,
                "/users",
                &As::Admin,
                Some(json!({"name": name})),
            )
            .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        let user: User = r.json().await.unwrap();
        if let Some(role) = role {
            self.put_member(&user.id, role, &As::Admin, StatusCode::NO_CONTENT)
                .await;
        }
        let id = UserId::from_uuid(user.id.parse().unwrap());
        (id, As::Session(self.s.session_for(id).await))
    }

    async fn put_member(&self, user: &str, role: &str, who: &As, want: StatusCode) {
        let r = self
            .send(
                Method::PUT,
                &format!("/orgs/acme/members/{user}"),
                who,
                Some(json!({"role": role})),
            )
            .await;
        let status = r.status();
        assert_eq!(status, want, "{}", r.text().await.unwrap());
    }
}

/// Who sends a request.
pub(crate) enum As {
    Admin,
    /// A personal token.
    Token(String),
    Session(String),
    Nobody,
}

impl Setup {
    /// A personal token for the signed-in `who`, capped at `role`.
    pub(crate) async fn token(&self, who: &As, role: &str) -> As {
        let r = self
            .send(
                Method::POST,
                "/orgs/acme/tokens",
                who,
                Some(json!({"name": "test", "role": role})),
            )
            .await;
        let status = r.status();
        let text = r.text().await.unwrap();
        assert_eq!(status, StatusCode::CREATED, "{text}");
        let t: hod_api::CreatedToken = serde_json::from_str(&text).unwrap();
        As::Token(t.token)
    }
}

#[tokio::test]
async fn every_route_refuses_anonymous_callers_on_a_private_project() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let doc: Value = serde_json::from_str(include_str!("../../../../api/openapi.json")).unwrap();
    let mut checked = 0;
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            // Operations open to everyone say `security: [{}]` and nothing
            // else: signing in, webhooks (signed instead), runner downloads.
            let security = op["security"].as_array();
            if security.is_some_and(|s| s.len() == 1 && s[0] == json!({})) {
                continue;
            }
            let concrete = path
                .strip_prefix("/api/v1")
                .unwrap_or(path)
                .replace("{org}", "acme")
                .replace("{project}", "APP")
                .replace("{number}", "1")
                .replace("{job}", "build")
                .replace("{service}", "db")
                .replace("{name}", "NAME")
                .replace("{user}", "0190a0a0-0000-7000-8000-000000000000")
                .replace("{id}", "0190a0a0-0000-7000-8000-000000000000")
                .replace("{digest}", &format!("sha256:{}", "0".repeat(64)));
            // Required query parameters are parsed before the handler runs.
            let query: Vec<String> = op["parameters"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|p| p["in"] == "query" && p["required"] == true)
                .map(|p| format!("{}=1", p["name"].as_str().unwrap()))
                .collect();
            let concrete = if query.is_empty() {
                concrete
            } else {
                format!("{concrete}?{}", query.join("&"))
            };
            let method: Method = method.to_uppercase().parse().unwrap();
            let r = t.send(method.clone(), &concrete, &As::Nobody, None).await;
            assert_eq!(
                r.status(),
                StatusCode::UNAUTHORIZED,
                "{method} {concrete} answered an anonymous caller"
            );
            assert_eq!(r.headers()["www-authenticate"], "Bearer");
            checked += 1;
        }
    }
    assert!(checked > 50, "only {checked} operations checked");
}

/// The status `authorize` means: denied ones exactly, allowed ones as
/// anything but 401, 403 and 404.
fn expected(principal: Principal, grants: &Grants, action: Action) -> Option<StatusCode> {
    match authorize(principal, grants, action) {
        Ok(()) => None,
        Err(Denied::SignIn) => Some(StatusCode::UNAUTHORIZED),
        Err(Denied::NotVisible) => Some(StatusCode::NOT_FOUND),
        Err(Denied::Needs(_) | Denied::NeedsBrowser) => Some(StatusCode::FORBIDDEN),
    }
}

#[tokio::test]
async fn roles_give_what_the_table_says() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (owner, owner_s) = t.user("olive", Some("owner")).await;
    let (member, member_s) = t.user("max", Some("member")).await;
    let owner_tok = As::Session(t.s.session_for(owner).await);
    let member_tok = As::Session(t.s.session_for(member).await);
    let (viewer, viewer_s) = t.user("vera", Some("viewer")).await;
    let (manager, manager_s) = t.user("mona", Some("viewer")).await;
    let (outsider, outsider_s) = t.user("otto", None).await;
    let r = t
        .send(
            Method::PUT,
            &format!("/orgs/acme/projects/APP/members/{manager}"),
            &As::Admin,
            Some(json!({"role": "manage"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);

    let grants = |org_role, project_role| Grants {
        org_role,
        project_role,
        ..Grants::NONE
    };
    let callers = [
        (
            "owner",
            Principal::User(owner),
            grants(Some(Role::Owner), None),
            owner_s,
        ),
        (
            "member",
            Principal::User(member),
            grants(Some(Role::Member), None),
            member_s,
        ),
        (
            "viewer",
            Principal::User(viewer),
            grants(Some(Role::Viewer), None),
            viewer_s,
        ),
        (
            "viewer + manage",
            Principal::User(manager),
            grants(Some(Role::Viewer), Some(ProjectRole::Manage)),
            manager_s,
        ),
        (
            "outsider",
            Principal::User(outsider),
            grants(None, None),
            outsider_s,
        ),
        (
            "anonymous",
            Principal::Anonymous,
            grants(None, None),
            As::Nobody,
        ),
        (
            "owner's read token",
            Principal::Token {
                user: owner,
                cap: TokenRole::Read,
            },
            grants(Some(Role::Owner), None),
            t.token(&owner_tok, "read").await,
        ),
        (
            "owner's run token",
            Principal::Token {
                user: owner,
                cap: TokenRole::Run,
            },
            grants(Some(Role::Owner), None),
            t.token(&owner_tok, "run").await,
        ),
        (
            "member's manage token",
            Principal::Token {
                user: member,
                cap: TokenRole::Manage,
            },
            grants(Some(Role::Member), None),
            t.token(&member_tok, "manage").await,
        ),
        (
            "owner's owner token",
            Principal::Token {
                user: owner,
                cap: TokenRole::Owner,
            },
            grants(Some(Role::Owner), None),
            t.token(&owner_tok, "owner").await,
        ),
    ];
    let trigger = t.trigger_body();
    let add = json!({"repo_url": t.repo.url()});
    let checks: [(Method, &str, Option<Value>, Action); 15] = [
        (
            Method::GET,
            "/orgs/acme/projects/APP/runs",
            None,
            Action::RunRead,
        ),
        (
            Method::GET,
            "/orgs/acme/projects/APP/runs/1",
            None,
            Action::RunRead,
        ),
        (
            Method::GET,
            "/orgs/acme/projects/APP/runs/1/jobs/build/rows",
            None,
            Action::RunRead,
        ),
        (
            Method::POST,
            "/orgs/acme/runs",
            Some(trigger),
            Action::RunTrigger,
        ),
        (
            Method::POST,
            "/orgs/acme/projects/APP/runs/1/cancel",
            None,
            Action::RunCancel,
        ),
        (
            Method::GET,
            "/orgs/acme/projects/APP/members",
            None,
            Action::ProjectMembers,
        ),
        // The project exists already: an owner gets it back.
        (
            Method::POST,
            "/orgs/acme/projects",
            Some(add),
            Action::ProjectAdd,
        ),
        (Method::GET, "/orgs/acme/forges", None, Action::ProjectAdd),
        (Method::GET, "/orgs/acme/runners", None, Action::OrgRead),
        (
            Method::POST,
            "/orgs/acme/runner-tokens",
            Some(json!({"pool": "default", "trust": "protected"})),
            Action::Runners,
        ),
        (Method::GET, "/orgs/acme/members", None, Action::OrgMembers),
        (
            Method::POST,
            "/orgs/acme/tokens",
            Some(json!({"name": "matrix"})),
            Action::TokenCreate,
        ),
        (Method::GET, "/orgs/acme/invites", None, Action::OrgMembers),
        (Method::GET, "/tokens", None, Action::OwnAccount),
        (Method::GET, "/server", None, Action::ServerInfo),
    ];
    for (name, principal, g, who) in &callers {
        for (method, path, body, action) in &checks {
            let r = t.send(method.clone(), path, who, body.clone()).await;
            let got = r.status();
            let text = r.text().await.unwrap();
            match expected(*principal, g, *action) {
                Some(want) => assert_eq!(got, want, "{name}: {method} {path}: {text}"),
                None => assert!(
                    ![401, 403, 404].contains(&got.as_u16()),
                    "{name} may {action:?}: {method} {path}: {got} {text}"
                ),
            }
        }
        // `my_role` says what the table gives, on the org and on the project.
        let r = t.send(Method::GET, "/orgs/acme/projects", who, None).await;
        if expected(*principal, g, Action::OrgBrowse).is_none() {
            let list: ProjectList = r.json().await.unwrap();
            let app = list.projects.iter().find(|p| p.name == t.project).unwrap();
            let want = hod_auth::project_role(*principal, g).map(|r| r.as_str());
            let got = app.my_role.map(|r| serde_json::to_value(r).unwrap());
            assert_eq!(
                got.as_ref().and_then(Value::as_str),
                want,
                "{name}: project my_role"
            );
        }
        let r = t.send(Method::GET, "/orgs/acme", who, None).await;
        if expected(*principal, g, Action::OrgRead).is_none() {
            let org: hod_api::Org = r.json().await.unwrap();
            let want = hod_auth::org_role(*principal, g).map(|r| r.as_str());
            let got = org.my_role.map(|r| serde_json::to_value(r).unwrap());
            assert_eq!(
                got.as_ref().and_then(Value::as_str),
                want,
                "{name}: org my_role"
            );
        }
    }
}

#[tokio::test]
async fn invite_links_let_people_join_once_each() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, owner) = t.user("olive", Some("owner")).await;
    let (_, member) = t.user("max", Some("member")).await;
    let (alice_id, alice) = t.user("alice", None).await;
    let (_, bob) = t.user("bob", None).await;

    // Only owners make invites.
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/invites",
            &member,
            Some(json!({"role": "viewer"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    for bad in [
        json!({"role": "viewer", "days": 31}),
        json!({"role": "viewer", "max_uses": 0}),
    ] {
        let r = t
            .send(Method::POST, "/orgs/acme/invites", &owner, Some(bad))
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/invites",
            &owner,
            Some(json!({"role": "member"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let created: hod_api::CreatedInvite = r.json().await.unwrap();
    assert_eq!(created.info.state, hod_api::InviteState::Live);
    assert_eq!((created.info.uses, created.info.max_uses), (0, 1));
    let (base, token) = created.url.split_once("/invite#").unwrap();
    assert_eq!(base, t.s.url.trim_end_matches('/'));
    assert!(token.starts_with("hod_inv_"), "{token}");

    // Tokens and the admin token can't accept; anonymous callers sign in.
    let accept = |token: &str| json!({ "token": token });
    let owner_token = t.token(&owner, "owner").await;
    for (who, want) in [
        (&As::Admin, StatusCode::FORBIDDEN),
        (&owner_token, StatusCode::FORBIDDEN),
        (&As::Nobody, StatusCode::UNAUTHORIZED),
    ] {
        let r = t
            .send(Method::POST, "/invites/accept", who, Some(accept(token)))
            .await;
        assert_eq!(r.status(), want);
    }

    let r = t
        .send(Method::POST, "/invites/accept", &alice, Some(accept(token)))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let joined: hod_api::AcceptedInvite = r.json().await.unwrap();
    assert_eq!(
        (joined.org.as_str(), joined.role),
        ("acme", hod_api::OrgRole::Member)
    );
    // Alice is a member now.
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &alice,
            Some(t.trigger_body()),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);

    // Used up, malformed and made-up secrets all get the same answer.
    let made_up = format!(
        "hod_inv_{}",
        token["hod_inv_".len()..].chars().rev().collect::<String>()
    );
    for tok in [token, "nonsense", made_up.as_str()] {
        let r = t
            .send(Method::POST, "/invites/accept", &bob, Some(accept(tok)))
            .await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let p: hod_api::Problem = r.json().await.unwrap();
        assert_eq!(p.code.as_deref(), Some("invite_invalid"));
    }

    // The list shows it used up; revoking a used one still works once.
    let r = t
        .send(Method::GET, "/orgs/acme/invites", &owner, None)
        .await;
    let list: hod_api::InviteList = r.json().await.unwrap();
    assert_eq!(list.invites[0].state, hod_api::InviteState::UsedUp);
    assert_eq!(list.invites[0].created_by_name.as_deref(), Some("olive"));
    let path = format!("/orgs/acme/invites/{}", list.invites[0].id);
    assert_eq!(
        t.send(Method::DELETE, &path, &owner, None).await.status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        t.send(Method::DELETE, &path, &owner, None).await.status(),
        StatusCode::NOT_FOUND
    );

    // A revoked invite lets nobody in.
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/invites",
            &owner,
            Some(json!({"role": "viewer", "max_uses": 5})),
        )
        .await;
    let created: hod_api::CreatedInvite = r.json().await.unwrap();
    let token = created.url.split_once('#').unwrap().1.to_string();
    let path = format!("/orgs/acme/invites/{}", created.info.id);
    assert_eq!(
        t.send(Method::DELETE, &path, &owner, None).await.status(),
        StatusCode::NO_CONTENT
    );
    let r = t
        .send(Method::POST, "/invites/accept", &bob, Some(accept(&token)))
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // A viewer invite leaves a member a member.
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/invites",
            &owner,
            Some(json!({"role": "viewer", "max_uses": 5})),
        )
        .await;
    let created: hod_api::CreatedInvite = r.json().await.unwrap();
    let token = created.url.split_once('#').unwrap().1.to_string();
    let r = t
        .send(
            Method::POST,
            "/invites/accept",
            &alice,
            Some(accept(&token)),
        )
        .await;
    let joined: hod_api::AcceptedInvite = r.json().await.unwrap();
    assert_eq!(joined.role, hod_api::OrgRole::Member);

    // Every step is in the audit log.
    let r = t
        .send(
            Method::GET,
            "/orgs/acme/audit?target=invites/",
            &As::Admin,
            None,
        )
        .await;
    let page: AuditPage = r.json().await.unwrap();
    let actions: Vec<&str> = page.events.iter().map(|e| e.action.as_str()).collect();
    assert!(
        actions.contains(&"InviteAccept") && actions.contains(&"OrgMembers"),
        "{actions:?}"
    );
    assert!(
        page.events
            .iter()
            .any(|e| e.action == "InviteAccept" && e.actor == alice_id.to_string())
    );
}

#[tokio::test]
async fn the_audit_log_filters_by_actor_action_target_and_time() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (olive_id, owner) = t.user("olive", Some("owner")).await;
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/projects/APP/runs/1/cancel",
            &owner,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    async fn audit_actions(t: &Setup, q: String) -> Vec<String> {
        let r = t
            .send(
                Method::GET,
                &format!("/orgs/acme/audit?{q}"),
                &As::Admin,
                None,
            )
            .await;
        let status = r.status();
        let text = r.text().await.unwrap();
        assert_eq!(status, StatusCode::OK, "{q}: {text}");
        let page: AuditPage = serde_json::from_str(&text).unwrap();
        page.events.into_iter().map(|e| e.action).collect()
    }
    let audit = |q: String| audit_actions(&t, q);
    // The admin token triggered the first run and gave olive her role.
    assert_eq!(
        audit("actor=admin&action=RunTrigger".to_string()).await,
        ["RunTrigger"]
    );
    assert_eq!(audit(format!("actor={olive_id}")).await, ["RunCancel"]);
    assert_eq!(
        audit("action=RunCancel,OrgMembers".to_string()).await,
        ["RunCancel", "OrgMembers"]
    );
    assert_eq!(audit("target=members/".to_string()).await, ["OrgMembers"]);
    assert!(
        audit("after=2999-01-01T00:00:00Z".to_string())
            .await
            .is_empty()
    );
    assert_eq!(
        audit("before=2999-01-01T00:00:00Z".to_string()).await.len(),
        3
    );
    for bad in [
        "actor=nobody",
        "action=Nope",
        "after=yesterday",
        "cursor=nope",
        "limit=0",
    ] {
        let r = t
            .send(
                Method::GET,
                &format!("/orgs/acme/audit?{bad}"),
                &As::Admin,
                None,
            )
            .await;
        assert_eq!(r.status(), StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test]
async fn server_admins_disable_users_and_make_admins() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (alice_id, alice) = t.user("alice", Some("member")).await;
    let (bob_id, _) = t.user("bob", Some("member")).await;
    let alice_token = t.token(&alice, "run").await;

    // Only server admins.
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{bob_id}"),
            &alice,
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // Making alice an admin lets her disable bob, but not herself.
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{alice_id}"),
            &As::Admin,
            Some(json!({"server_admin": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let u: User = r.json().await.unwrap();
    assert!(u.server_admin);
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{alice_id}"),
            &alice,
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{alice_id}"),
            &alice,
            Some(json!({"server_admin": false})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);

    // Disabling alice ends her session and token.
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{alice_id}"),
            &As::Admin,
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let u: User = r.json().await.unwrap();
    assert!(u.disabled);
    for who in [&alice, &alice_token] {
        let r = t.send(Method::GET, "/orgs/acme/projects", who, None).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let r = t
        .send(
            Method::PATCH,
            &format!("/users/{alice_id}"),
            &As::Admin,
            Some(json!({"disabled": false})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = t
        .send(Method::GET, "/orgs/acme/projects", &alice_token, None)
        .await;
    assert_eq!(r.status(), StatusCode::OK);

    let r = t
        .send(
            Method::PATCH,
            "/users/0190a0a0-0000-7000-8000-000000000000",
            &As::Admin,
            Some(json!({"disabled": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn your_tokens_across_orgs_need_a_browser() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, alice) = t.user("alice", Some("member")).await;
    let tok = t.token(&alice, "run").await;
    let r = t.send(Method::GET, "/tokens", &alice, None).await;
    assert_eq!(r.status(), StatusCode::OK);
    let list: hod_api::PersonalTokenList = r.json().await.unwrap();
    assert_eq!(list.tokens.len(), 1);
    assert_eq!(list.tokens[0].org, "acme");
    let r = t.send(Method::GET, "/tokens", &tok, None).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let r = t.send(Method::GET, "/tokens", &As::Admin, None).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn members_carry_identities_and_the_rules_role() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (alice_id, _) = t.user("alice", Some("viewer")).await;
    let r = t
        .send(Method::GET, "/orgs/acme/members", &As::Admin, None)
        .await;
    let list: OrgMemberList = r.json().await.unwrap();
    let alice = list
        .members
        .iter()
        .find(|m| m.user == alice_id.to_string())
        .unwrap();
    // Made through the API: no identities, never signed in, no rule.
    assert!(alice.identities.is_empty());
    assert_eq!((alice.last_sign_in_at, alice.rule_role), (None, None));
    assert_eq!(alice.source, "manual");
}

#[tokio::test]
async fn a_member_gets_the_orgs_default_project_role() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, member) = t.user("max", Some("member")).await;
    let cancel = "/orgs/acme/projects/APP/runs/1/cancel";
    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme",
            &As::Admin,
            Some(json!({"default_project_role": "read"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = t.send(Method::POST, cancel, &member, None).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
    let p: hod_api::Problem = r.json().await.unwrap();
    assert_eq!(p.detail, "needs the run role on the project");
    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme",
            &As::Admin,
            Some(json!({"default_project_role": "run"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let r = t.send(Method::POST, cancel, &member, None).await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn public_projects_are_read_without_signing_in() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let other = GitRepo::new("private", &[(".hod/pipeline.yaml", PIPELINE)]);
    let sha = other.git(&["rev-parse", "HEAD"]);
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &As::Admin,
            Some(json!({"repo_url": other.url(), "sha": sha, "ref": "refs/heads/trunk"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let private = r.json::<hod_api::Run>().await.unwrap().project;
    let private_runs = format!("/orgs/acme/projects/{private}/runs");

    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme/projects/APP",
            &As::Admin,
            Some(json!({"public": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let p: hod_api::Project = r.json().await.unwrap();
    assert!(p.public);

    for path in [
        "/orgs/acme/projects/APP/runs",
        "/orgs/acme/projects/APP/runs/1",
        "/orgs/acme/projects/APP/runs/1/jobs/build",
        "/orgs/acme/projects/APP/runs/1/jobs/build/rows",
        "/orgs/acme/projects/APP/runs/1/jobs/build/log",
    ] {
        let r = t.send(Method::GET, path, &As::Nobody, None).await;
        assert_eq!(r.status(), StatusCode::OK, "GET {path}");
    }
    let r = t
        .send(
            Method::GET,
            "/orgs/acme/events?project=APP",
            &As::Nobody,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    drop(r);

    // Lists show the public project only.
    let page: RunPage = t
        .send(Method::GET, "/orgs/acme/runs", &As::Nobody, None)
        .await
        .json()
        .await
        .unwrap();
    assert!(!page.runs.is_empty());
    assert!(
        page.runs.iter().all(|r| r.project == t.project),
        "{:?}",
        page.runs
    );
    let projects: ProjectList = t
        .send(Method::GET, "/orgs/acme/projects", &As::Nobody, None)
        .await
        .json()
        .await
        .unwrap();
    let names: Vec<_> = projects.projects.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, [t.project.as_str()]);
    let (_, outsider) = t.user("otto", None).await;
    let r = t.send(Method::GET, &private_runs, &outsider, None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);

    // Reading only: changes still need a role.
    for (method, path) in [
        (Method::POST, "/orgs/acme/projects/APP/runs/1/cancel"),
        (Method::GET, "/orgs/acme/projects/APP/secrets/X"),
        (Method::GET, private_runs.as_str()),
    ] {
        let r = t.send(method.clone(), path, &As::Nobody, None).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/projects/APP/runs/1/cancel",
            &outsider,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

impl Setup {
    /// Opens the stream at `path` as `who`.
    pub(crate) async fn stream(&self, path: &str, who: &As) -> SseStream {
        let mut r = self.c.get(format!(
            "{}/api/v1{}",
            self.s.url,
            path.replace("APP", &self.project)
        ));
        r = match who {
            As::Admin => r.bearer_auth(TEST_TOKEN),
            As::Token(t) => r.bearer_auth(t),
            As::Session(cookie) => r.header("cookie", cookie),
            As::Nobody => r,
        };
        SseStream::open(r).await
    }
}

/// Waits for `s` to close, skipping what it still sends.
pub(crate) async fn closes(s: &mut SseStream) {
    while s.next().await.is_some() {}
}

#[tokio::test]
async fn open_streams_end_when_access_changes() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let set_public = async |public: bool| {
        let r = t
            .send(
                Method::PATCH,
                "/orgs/acme/projects/APP",
                &As::Admin,
                Some(json!({ "public": public })),
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK);
    };
    set_public(true).await;
    let job = "/orgs/acme/projects/APP/runs/1/jobs/build";
    let paths = [
        "/orgs/acme/events".to_string(),
        "/orgs/acme/events?project=APP".to_string(),
        format!("{job}/log/stream"),
        format!("{job}/rows/stream"),
    ];
    let mut anonymous = Vec::new();
    for p in &paths {
        anonymous.push(t.stream(p, &As::Nobody).await);
    }
    let (bob_id, bob) = t.user("bob", Some("member")).await;
    let mut bobs = t.stream("/orgs/acme/events", &bob).await;
    assert_eq!(bobs.next().await.unwrap().event, "hello");

    // Made private: the anonymous streams end, and can't be opened again.
    set_public(false).await;
    for s in &mut anonymous {
        closes(s).await;
    }
    for p in &paths {
        let r = t.send(Method::GET, p, &As::Nobody, None).await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "GET {p}");
    }
    // Every stream of the org ends; bob reconnects and still may read.
    closes(&mut bobs).await;
    let mut bobs = t.stream("/orgs/acme/events", &bob).await;
    assert_eq!(bobs.next().await.unwrap().event, "hello");

    // Removed from the org: bob's stream ends.
    let r = t
        .send(
            Method::DELETE,
            &format!("/orgs/acme/members/{bob_id}"),
            &As::Admin,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    closes(&mut bobs).await;
    let r = t.send(Method::GET, "/orgs/acme/events", &bob, None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

/// The name in the next `project` event on `s`, skipping others.
async fn next_project(s: &mut SseStream) -> String {
    loop {
        let e = s.next().await.expect("the stream closed");
        if e.event == "project" {
            let hint: hod_api::ProjectHint = serde_json::from_value(e.data).unwrap();
            return hint.name;
        }
        assert_ne!(e.event, "resync", "{e:?}");
    }
}

#[tokio::test]
async fn open_streams_learn_of_new_projects() {
    // KIL-166: a stream limited to the public projects works them out again
    // when a project is created, so a new public project's runs reach it.
    let Some(t) = Setup::new().await else {
        return;
    };
    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme/projects/APP",
            &As::Admin,
            Some(json!({ "public": true })),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let mut admin = t.stream("/orgs/acme/events", &As::Admin).await;
    let mut anonymous = t.stream("/orgs/acme/events", &As::Nobody).await;
    let mut one_project = t.stream("/orgs/acme/events?project=APP", &As::Admin).await;
    for s in [&mut admin, &mut anonymous, &mut one_project] {
        assert_eq!(s.next().await.unwrap().event, "hello");
    }
    let add = async |repo: &GitRepo, public: bool| -> String {
        let r = t
            .send(
                Method::POST,
                "/orgs/acme/projects",
                &As::Admin,
                Some(json!({"repo_url": repo.url(), "public": public})),
            )
            .await;
        assert_eq!(r.status(), StatusCode::CREATED);
        r.json::<hod_api::CreatedProject>()
            .await
            .unwrap()
            .project
            .name
    };
    let hidden = GitRepo::new("hidden", &[(".hod/pipeline.yaml", PIPELINE)]);
    let shown = GitRepo::new("shown", &[(".hod/pipeline.yaml", PIPELINE)]);
    let private = add(&hidden, false).await;
    let public = add(&shown, true).await;

    // The org's whole stream hears of both; the anonymous one of the
    // public one only, and a project's stream of neither.
    assert_eq!(next_project(&mut admin).await, private);
    assert_eq!(next_project(&mut admin).await, public);
    assert_eq!(next_project(&mut anonymous).await, public);
    // A first run creates a project too.
    let third = GitRepo::new("third", &[(".hod/pipeline.yaml", PIPELINE)]);
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &As::Admin,
            Some(json!({"repo_url": third.url(), "ref": "refs/heads/trunk"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let third_name = r.json::<hod_api::Run>().await.unwrap().project;
    assert_eq!(next_project(&mut admin).await, third_name);

    // The new public project's runs reach the anonymous stream.
    let sha = shown.git(&["rev-parse", "HEAD"]);
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &As::Admin,
            Some(json!({"repo_url": shown.url(), "sha": sha, "ref": "refs/heads/trunk"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    loop {
        let e = anonymous.next().await.unwrap();
        assert_ne!(e.event, "project", "{e:?}");
        if e.event == "run" {
            let hint: hod_api::RunHint = serde_json::from_value(e.data).unwrap();
            if hint.project == public {
                break;
            }
            assert_eq!(hint.project, t.project);
        }
    }
    // Nothing about other projects on the project's own stream.
    while let Ok(e) = one_project
        .next_within(std::time::Duration::from_millis(500))
        .await
    {
        let e = e.expect("the stream closed");
        assert_ne!(e.event, "project", "{e:?}");
    }
}

#[tokio::test]
async fn a_first_trigger_that_finds_the_project_made_meanwhile_needs_the_run_role() {
    let Some(t) = Setup::new().await else {
        return;
    };
    // The project exists (Setup's run made it): a trigger checked only for
    // creating it doesn't start a run on it.
    let sha = t.repo.git(&["rev-parse", "HEAD"]);
    let repo =
        hod_server::trigger::resolve(&t.s.app, hod_server::trigger::Target::Url(&t.repo.url()))
            .await
            .unwrap();
    let r = hod_server::trigger::trigger(
        &t.s.app,
        t.s.app.org,
        repo,
        &sha,
        "refs/heads/trunk",
        hod_server::trigger::ManualActor {
            name: "bob",
            user: None,
        },
        true,
    )
    .await;
    assert!(
        matches!(r, Err(hod_server::trigger::Error::ProjectExists)),
        "{r:?}"
    );
    let runs: RunPage = t
        .send(
            Method::GET,
            "/orgs/acme/projects/APP/runs",
            &As::Admin,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(runs.runs.len(), 1);
    // A new repository's first trigger creates its project.
    let other = GitRepo::new("auth-first", &[(".hod/pipeline.yaml", PIPELINE)]);
    let sha = other.git(&["rev-parse", "HEAD"]);
    let repo =
        hod_server::trigger::resolve(&t.s.app, hod_server::trigger::Target::Url(&other.url()))
            .await
            .unwrap();
    let r = hod_server::trigger::trigger(
        &t.s.app,
        t.s.app.org,
        repo,
        &sha,
        "refs/heads/trunk",
        hod_server::trigger::ManualActor {
            name: "bob",
            user: None,
        },
        true,
    )
    .await;
    assert!(r.is_ok(), "{r:?}");
}

#[tokio::test]
async fn an_org_keeps_an_owner_and_project_roles_need_membership() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (owner, owner_s) = t.user("olive", Some("owner")).await;
    let (outsider, _) = t.user("otto", None).await;
    // The last owner can't step down, even through the admin token.
    t.put_member(
        &owner.to_string(),
        "member",
        &As::Admin,
        StatusCode::CONFLICT,
    )
    .await;
    let r = t
        .send(
            Method::DELETE,
            &format!("/orgs/acme/members/{owner}"),
            &owner_s,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::CONFLICT);

    let r = t
        .send(
            Method::PUT,
            &format!("/orgs/acme/projects/APP/members/{outsider}"),
            &owner_s,
            Some(json!({"role": "run"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::UNPROCESSABLE_ENTITY);

    // Leaving the org drops the project role with it.
    t.put_member(
        &outsider.to_string(),
        "viewer",
        &owner_s,
        StatusCode::NO_CONTENT,
    )
    .await;
    let r = t
        .send(
            Method::PUT,
            &format!("/orgs/acme/projects/APP/members/{outsider}"),
            &owner_s,
            Some(json!({"role": "run"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let r = t
        .send(
            Method::DELETE,
            &format!("/orgs/acme/members/{outsider}"),
            &owner_s,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let members: hod_api::ProjectMemberList = t
        .send(
            Method::GET,
            "/orgs/acme/projects/APP/members",
            &owner_s,
            None,
        )
        .await
        .json()
        .await
        .unwrap();
    assert!(members.members.is_empty());
    let list: OrgMemberList = t
        .send(Method::GET, "/orgs/acme/members", &owner_s, None)
        .await
        .json()
        .await
        .unwrap();
    let names: Vec<_> = list.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["olive"]);
}

#[tokio::test]
async fn changes_go_to_the_audit_log() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let (_, member) = t.user("max", Some("member")).await;
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &member,
            Some(t.trigger_body()),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let page: AuditPage = t
        .send(Method::GET, "/orgs/acme/audit?limit=2", &As::Admin, None)
        .await
        .json()
        .await
        .unwrap();
    let got: Vec<_> = page
        .events
        .iter()
        .map(|e| {
            (
                e.action.as_str(),
                e.target.as_str(),
                e.actor_name.as_deref(),
            )
        })
        .collect();
    let target = format!("{}/runs/2", t.project);
    assert_eq!(got[0], ("RunTrigger", target.as_str(), Some("max")));
    assert_eq!(got[1].0, "OrgMembers");
    assert!(page.next_cursor.is_some());
    // Users without the owner role can't read it.
    let r = t.send(Method::GET, "/orgs/acme/audit", &member, None).await;
    assert_eq!(r.status(), StatusCode::FORBIDDEN);
}

/// The audit log records the client's address: the peer's, or what a
/// trusted proxy reported in `X-Forwarded-For` (design/public-exposure.md,
/// section 1).
#[tokio::test]
async fn the_audit_log_records_the_clients_ip() {
    for (trusted, want) in [(Some("127.0.0.1"), "198.51.100.7"), (None, "127.0.0.1")] {
        let Some(s) = TestServer::start_opts(TestOptions {
            trusted_proxies: trusted.map(String::from),
            ..Default::default()
        })
        .await
        else {
            return;
        };
        let c = hod_tls::client();
        let r = c
            .post(format!("{}/api/v1/users", s.url))
            .bearer_auth(TEST_TOKEN)
            .json(&json!({"name": "ivy"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::CREATED);
        let user: User = r.json().await.unwrap();
        // A spoofed entry on the left, then the proxy's own.
        let r = c
            .put(format!("{}/api/v1/orgs/acme/members/{}", s.url, user.id))
            .bearer_auth(TEST_TOKEN)
            .header("x-forwarded-for", "203.0.113.66, 198.51.100.7")
            .json(&json!({"role": "member"}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NO_CONTENT);
        let page: AuditPage = c
            .get(format!("{}/api/v1/orgs/acme/audit?limit=1", s.url))
            .bearer_auth(TEST_TOKEN)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let e = &page.events[0];
        assert_eq!(e.action, "OrgMembers", "{e:?}");
        assert_eq!(e.ip, Some(want.parse().unwrap()), "trusted {trusted:?}");
    }
}

#[tokio::test]
async fn a_users_login_code_signs_the_browser_in_as_that_user() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let r = t
        .send(
            Method::POST,
            "/users",
            &As::Admin,
            Some(json!({"name": "root", "server_admin": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let user: User = r.json().await.unwrap();
    let session = As::Session(
        t.s.session_for(UserId::from_uuid(user.id.parse().unwrap()))
            .await,
    );
    let r = t
        .send(Method::POST, "/sessions/codes", &session, None)
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let code: hod_api::LoginCode = r.json().await.unwrap();
    let r = t
        .send(
            Method::POST,
            "/sessions",
            &As::Nobody,
            Some(json!({"code": code.code})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    let cookie = r.headers()["set-cookie"].to_str().unwrap();
    let cookie = As::Session(cookie.split(';').next().unwrap().to_string());
    // The new session is the user's, not the admin token's: it is
    // recorded as the user, and ends with the user's access.
    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme",
            &cookie,
            Some(json!({"default_project_role": "read"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);
    let page: AuditPage = t
        .send(Method::GET, "/orgs/acme/audit?limit=1", &As::Admin, None)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(page.events[0].action, "OrgSettings");
    assert_eq!(page.events[0].actor, user.id);
}

#[tokio::test]
async fn search_finds_only_what_the_caller_may_read() {
    let Some(t) = Setup::new().await else {
        return;
    };
    let other = GitRepo::new("hidden", &[(".hod/pipeline.yaml", PIPELINE)]);
    other.commit_with("Rotate staging certificates", &[]);
    let r = t
        .send(
            Method::POST,
            "/orgs/acme/runs",
            &As::Admin,
            Some(json!({"repo_url": other.url()})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::CREATED);
    let hidden = r.json::<hod_api::Run>().await.unwrap().project;
    let r = t
        .send(
            Method::PATCH,
            "/orgs/acme/projects/APP",
            &As::Admin,
            Some(json!({"public": true})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::OK);

    let search = async |query: &str, who: &As| -> hod_api::SearchResults {
        let r = t
            .send(
                Method::GET,
                &format!("/orgs/acme/search?{query}"),
                who,
                None,
            )
            .await;
        assert_eq!(r.status(), StatusCode::OK, "search {query}");
        r.json().await.unwrap()
    };
    let projects = |s: &hod_api::SearchResults| -> Vec<String> {
        s.projects.iter().map(|p| p.name.clone()).collect()
    };
    let runs = |s: &hod_api::SearchResults| -> Vec<String> {
        s.runs
            .iter()
            .map(|r| format!("{}#{}", r.project, r.number))
            .collect()
    };

    // Everything, for the admin token; titles and project names match.
    let all = search("q=hod-fixture", &As::Admin).await;
    assert_eq!(projects(&all).len(), 2);
    let certs = search("q=staging%20CERT", &As::Admin).await;
    assert_eq!(runs(&certs), [format!("{hidden}#1")]);
    assert_eq!(certs.runs[0].title, "Rotate staging certificates");
    assert_eq!(certs.runs[0].jobs.len(), 1, "with its jobs");

    // Not signed in, or signed in outside the org: the public project only.
    let (_, outsider) = t.user("otto", None).await;
    for who in [&As::Nobody, &outsider] {
        let s = search("q=hod-fixture", who).await;
        assert_eq!(projects(&s), std::slice::from_ref(&t.project));
        assert!(search("q=staging", who).await.runs.is_empty());
        let scoped = search(&format!("q=%231&project={hidden}"), who).await;
        assert_eq!(scoped, hod_api::SearchResults::default());
    }
    let public = search("q=%231", &As::Nobody).await;
    assert_eq!(runs(&public), [format!("{}#1", t.project)]);

    // Blank text finds nothing; a bad limit is refused.
    assert_eq!(
        search("q=%20", &As::Admin).await,
        hod_api::SearchResults::default()
    );
    let r = t
        .send(
            Method::GET,
            "/orgs/acme/search?q=x&limit=0",
            &As::Admin,
            None,
        )
        .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}
