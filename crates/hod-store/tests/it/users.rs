//! Users, memberships and what they grant (design/auth.md, section 2).

use hod_auth::{Grants, ProjectRole, Role};
use hod_store::testing::database;
use hod_store::{
    AuditActor, AuditFilter, Error, NewAuditEvent, OrgId, SessionOwner, Store, UserId, Visible,
    sessions::SessionLimits,
};
use uuid::Uuid;

async fn setup(store: &Store) -> (OrgId, Uuid) {
    let org = store.ensure_org("acme").await.unwrap();
    let project = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/app"),
            "app",
            "main",
        )
        .await
        .unwrap()
        .0;
    (org, project.id)
}

async fn user(store: &Store, name: &str) -> UserId {
    store.create_user(name, None, false).await.unwrap().id
}

#[tokio::test]
async fn grants_follow_memberships() {
    let Some(store) = database().await else {
        return;
    };
    let (org, app) = setup(&store).await;
    let alice = user(&store, "alice").await;

    let g = store.grants(org, Some(app), Some(alice)).await.unwrap();
    assert_eq!(g, Grants::NONE);
    assert_eq!(
        store.grants(org, Some(app), None).await.unwrap(),
        Grants::NONE
    );

    store
        .set_org_member(org, alice, Role::Viewer)
        .await
        .unwrap();
    store
        .set_project_member(org, app, alice, ProjectRole::Manage)
        .await
        .unwrap();
    store
        .set_default_project_role(org, ProjectRole::Read)
        .await
        .unwrap();
    let g = store.grants(org, Some(app), Some(alice)).await.unwrap();
    assert_eq!(g.org_role, Some(Role::Viewer));
    assert_eq!(g.project_role, Some(ProjectRole::Manage));
    assert_eq!(g.org_default, ProjectRole::Read);
    assert!(!g.public && !g.server_admin);

    // Org-level grants carry no project role.
    let g = store.grants(org, None, Some(alice)).await.unwrap();
    assert_eq!(g.project_role, None);
    assert_eq!(g.org_role, Some(Role::Viewer));
}

#[tokio::test]
async fn public_projects_show_in_grants_and_visibility() {
    let Some(store) = database().await else {
        return;
    };
    let (org, app) = setup(&store).await;
    let web = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/web"),
            "web",
            "main",
        )
        .await
        .unwrap()
        .0;
    assert!(!store.grants(org, None, None).await.unwrap().public);

    store.set_project_public(org, app, true).await.unwrap();
    assert!(store.grants(org, None, None).await.unwrap().public);
    assert!(store.grants(org, Some(app), None).await.unwrap().public);
    assert!(!store.grants(org, Some(web.id), None).await.unwrap().public);
    assert_eq!(store.public_projects(org).await.unwrap(), [app]);

    let visible = Visible::Projects(store.public_projects(org).await.unwrap());
    let names: Vec<_> = store
        .list_projects(org, &visible, None)
        .await
        .unwrap()
        .into_iter()
        .map(|p| (p.name, p.public))
        .collect();
    assert_eq!(names, [("app".to_string(), true)]);
    assert!(store.project(org, "app").await.unwrap().unwrap().public);
    assert_eq!(store.project(org, "nope").await.unwrap(), None);
}

#[tokio::test]
async fn an_org_keeps_its_last_owner() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _) = setup(&store).await;
    let (alice, bob) = (user(&store, "alice").await, user(&store, "bob").await);

    store.set_org_member(org, alice, Role::Owner).await.unwrap();
    assert!(matches!(
        store.set_org_member(org, alice, Role::Member).await,
        Err(Error::LastOwner)
    ));
    assert!(matches!(
        store.remove_org_member(org, alice).await,
        Err(Error::LastOwner)
    ));

    store.set_org_member(org, bob, Role::Owner).await.unwrap();
    store
        .set_org_member(org, alice, Role::Member)
        .await
        .unwrap();
    assert!(matches!(
        store.remove_org_member(org, bob).await,
        Err(Error::LastOwner)
    ));
    let roles: Vec<_> = store
        .org_members(org)
        .await
        .unwrap()
        .into_iter()
        .map(|m| (m.name, m.role))
        .collect();
    assert_eq!(
        roles,
        [
            ("alice".to_string(), Role::Member),
            ("bob".to_string(), Role::Owner)
        ]
    );
    // A member who isn't an owner can always leave.
    assert!(store.remove_org_member(org, alice).await.unwrap());
}

#[tokio::test]
async fn project_roles_need_and_go_with_the_membership() {
    let Some(store) = database().await else {
        return;
    };
    let (org, app) = setup(&store).await;
    let alice = user(&store, "alice").await;
    assert!(matches!(
        store
            .set_project_member(org, app, alice, ProjectRole::Run)
            .await,
        Err(Error::NotMember)
    ));
    assert!(matches!(
        store
            .set_org_member(org, UserId::from_uuid(Uuid::now_v7()), Role::Member)
            .await,
        Err(Error::NoSuchUser)
    ));

    store
        .set_org_member(org, alice, Role::Member)
        .await
        .unwrap();
    store
        .set_project_member(org, app, alice, ProjectRole::Manage)
        .await
        .unwrap();
    assert_eq!(store.project_members(org, app).await.unwrap().len(), 1);
    store.remove_org_member(org, alice).await.unwrap();
    assert!(store.project_members(org, app).await.unwrap().is_empty());
}

#[tokio::test]
async fn user_sessions_end_with_the_user() {
    let Some(store) = database().await else {
        return;
    };
    let limits = SessionLimits::default();
    let alice = user(&store, "alice").await;
    let an_hour_ago = store.clock().now() - std::time::Duration::from_secs(3600);
    store
        .create_session(
            b"user-session",
            SessionOwner::User(alice),
            Some("okta"),
            Some(an_hour_ago),
            limits,
        )
        .await
        .unwrap();
    store
        .create_session(
            b"admin-session",
            SessionOwner::Admin(b"fp"),
            None,
            None,
            limits,
        )
        .await
        .unwrap();

    let live = |hash: &'static [u8], admin: &'static [u8]| {
        let store = store.clone();
        async move {
            let s = store.live_session(hash, admin, limits).await.unwrap();
            s.map(|s| s.owner)
        }
    };
    assert_eq!(live(b"user-session", b"other").await, Some(Some(alice)));
    assert_eq!(live(b"admin-session", b"fp").await, Some(None));
    // Sessions keep the provider they signed in through, and when.
    let s = store
        .live_session(b"user-session", b"other", limits)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(s.provider.as_deref(), Some("okta"));
    // The provider's own sign-in time, not the session's start.
    assert!((s.authenticated_at - an_hour_ago).abs() < time::Duration::seconds(1));
    // An admin session ends with the admin token; a user's doesn't.
    assert_eq!(live(b"admin-session", b"other").await, None);

    sqlx::query("UPDATE users SET disabled_at = now() WHERE id = $1")
        .bind(alice.as_uuid())
        .execute(store.pool())
        .await
        .unwrap();
    assert_eq!(live(b"user-session", b"other").await, None);
    let g = store.grants(store.ensure_org("acme").await.unwrap(), None, Some(alice));
    assert!(!g.await.unwrap().server_admin);
}

#[tokio::test]
async fn the_audit_log_reads_newest_first() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _) = setup(&store).await;
    let alice = store
        .create_user("alice", Some("alice@example.com"), true)
        .await
        .unwrap();
    for (actor, action) in [
        (AuditActor::AdminToken, "OrgMembers"),
        (AuditActor::User(alice.id), "RunTrigger"),
    ] {
        store
            .record_audit(
                org,
                &NewAuditEvent {
                    actor,
                    action,
                    target: "app/runs/1".into(),
                    details: serde_json::json!({"n": 1}),
                    ip: None,
                },
            )
            .await
            .unwrap();
    }
    let all = AuditFilter::default();
    let events = store.audit_events(org, &all, None, 10).await.unwrap();
    let got: Vec<_> = events
        .iter()
        .map(|e| (e.action.as_str(), e.actor, e.actor_name.as_deref()))
        .collect();
    assert_eq!(
        got,
        [
            ("RunTrigger", AuditActor::User(alice.id), Some("alice")),
            ("OrgMembers", AuditActor::AdminToken, None),
        ]
    );
    assert_eq!(events[0].details, serde_json::json!({"n": 1}));
    let older = store
        .audit_events(org, &all, Some(events[0].id), 10)
        .await
        .unwrap();
    assert_eq!(older.len(), 1);

    // Filters narrow the list: by actor, action, target prefix and time.
    let count = |f: AuditFilter| {
        let store = store.clone();
        async move { store.audit_events(org, &f, None, 10).await.unwrap().len() }
    };
    let f = |actor, actions: &[&str], target: Option<&str>| AuditFilter {
        actor,
        actions: actions.iter().map(|a| a.to_string()).collect(),
        target_prefix: target.map(String::from),
        ..AuditFilter::default()
    };
    assert_eq!(count(f(Some(AuditActor::AdminToken), &[], None)).await, 1);
    assert_eq!(
        count(f(Some(AuditActor::User(alice.id)), &[], None)).await,
        1
    );
    assert_eq!(count(f(None, &["RunTrigger", "OrgMembers"], None)).await, 2);
    assert_eq!(count(f(None, &["Runners"], None)).await, 0);
    assert_eq!(count(f(None, &[], Some("app/"))).await, 2);
    // A prefix's own `%` and `_` are taken literally.
    assert_eq!(count(f(None, &[], Some("app%"))).await, 0);
    assert_eq!(count(f(None, &[], Some("ap_/"))).await, 0);
    let now = store.clock().now();
    let later = AuditFilter {
        after: Some(now + std::time::Duration::from_secs(60)),
        ..AuditFilter::default()
    };
    assert_eq!(count(later).await, 0);
    let earlier = AuditFilter {
        before: Some(now + std::time::Duration::from_secs(60)),
        ..AuditFilter::default()
    };
    assert_eq!(count(earlier).await, 2);
}

#[tokio::test]
async fn audit_events_keep_the_clients_ip() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _) = setup(&store).await;
    let ips: [Option<std::net::IpAddr>; 3] = [
        Some("198.51.100.7".parse().unwrap()),
        Some("2001:db8::1".parse().unwrap()),
        None,
    ];
    for ip in ips {
        let e = NewAuditEvent {
            actor: AuditActor::AdminToken,
            action: "OrgMembers",
            target: "app".into(),
            details: serde_json::json!({}),
            ip,
        };
        store.record_audit(org, &e).await.unwrap();
    }
    let events = store
        .audit_events(org, &AuditFilter::default(), None, 10)
        .await
        .unwrap();
    let mut got: Vec<_> = events.iter().map(|e| e.ip).collect();
    got.reverse();
    assert_eq!(got, ips);
}

#[tokio::test]
async fn invites_join_once_each_and_never_lower_a_role() {
    let Some(store) = database().await else {
        return;
    };
    let (org, _) = setup(&store).await;
    let owner = user(&store, "olga").await;
    store.set_org_member(org, owner, Role::Owner).await.unwrap();
    let new = |role, max_uses| hod_store::NewInvite {
        role,
        max_uses,
        days: 7,
        created_by: Some(owner),
    };

    let inv = store
        .create_invite(org, b"two", &new(Role::Member, 2))
        .await
        .unwrap();
    assert_eq!((inv.role, inv.uses, inv.max_uses), (Role::Member, 0, 2));
    assert_eq!(inv.created_by_name.as_deref(), Some("olga"));

    let (alice, bob, carol) = (
        user(&store, "alice").await,
        user(&store, "bob").await,
        user(&store, "carol").await,
    );
    let got = store.accept_invite(b"two", alice).await.unwrap().unwrap();
    assert_eq!(
        (got.org, got.org_name.as_str(), got.role),
        (org, "acme", Role::Member)
    );
    assert!(store.accept_invite(b"two", bob).await.unwrap().is_some());
    // Used up.
    assert_eq!(store.accept_invite(b"two", carol).await.unwrap(), None);
    assert_eq!(store.list_invites(org).await.unwrap()[0].uses, 2);
    // No such invite.
    assert_eq!(store.accept_invite(b"nope", carol).await.unwrap(), None);

    // Revoked.
    let inv = store
        .create_invite(org, b"rev", &new(Role::Viewer, 5))
        .await
        .unwrap();
    assert!(store.revoke_invite(org, inv.id).await.unwrap());
    assert!(!store.revoke_invite(org, inv.id).await.unwrap());
    assert_eq!(store.accept_invite(b"rev", carol).await.unwrap(), None);

    // Expired.
    store
        .create_invite(org, b"old", &new(Role::Viewer, 5))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE org_invites SET expires_at = now() - interval '1 second' WHERE token_hash = 'old'",
    )
    .execute(store.pool())
    .await
    .unwrap();
    assert_eq!(store.accept_invite(b"old", carol).await.unwrap(), None);

    // A disabled user can't join.
    store
        .create_invite(org, b"many", &new(Role::Viewer, 9))
        .await
        .unwrap();
    store.set_user_disabled(carol, true).await.unwrap();
    assert_eq!(store.accept_invite(b"many", carol).await.unwrap(), None);
    store.set_user_disabled(carol, false).await.unwrap();

    // A viewer invite leaves the owner an owner, and a member a member.
    let got = store.accept_invite(b"many", owner).await.unwrap().unwrap();
    assert_eq!(got.role, Role::Owner);
    let got = store.accept_invite(b"many", alice).await.unwrap().unwrap();
    assert_eq!(got.role, Role::Member);

    // A member by the role rule becomes a manual member; the rule's role
    // stays beside it, so the higher of the two still counts.
    store
        .set_rule_role(org, carol, Some(Role::Member))
        .await
        .unwrap();
    let got = store.accept_invite(b"many", carol).await.unwrap().unwrap();
    assert_eq!(got.role, Role::Member);
    let carol_row = store
        .org_members(org)
        .await
        .unwrap()
        .into_iter()
        .find(|m| m.user == carol)
        .unwrap();
    assert_eq!(carol_row.source, "manual");
    assert_eq!(carol_row.rule_role, Some(Role::Member));
}

#[tokio::test]
async fn members_carry_their_identities_and_last_sign_in() {
    let Some(store) = database().await else {
        return;
    };
    let (org, app) = setup(&store).await;
    let alice = store
        .sign_in_user(&hod_store::SignedInIdentity {
            issuer: "https://github.com",
            subject: "42",
            login: "alice-gh",
            name: "Alice",
            email: Some("alice@example.com"),
            config_admin: false,
        })
        .await
        .unwrap();
    assert!(alice.last_sign_in_at.is_some());
    store
        .set_org_member(org, alice.id, Role::Member)
        .await
        .unwrap();
    store
        .set_project_member(org, app, alice.id, ProjectRole::Manage)
        .await
        .unwrap();
    let m = &store.org_members(org).await.unwrap()[0];
    assert_eq!(m.email.as_deref(), Some("alice@example.com"));
    assert!(m.last_sign_in_at.is_some());
    assert_eq!(
        m.identities,
        [hod_store::Identity {
            issuer: "https://github.com".into(),
            login: "alice-gh".into()
        }]
    );
    assert_eq!(
        store.project_members(org, app).await.unwrap()[0].identities,
        m.identities
    );
    // A user made through the API has signed in nowhere.
    let bob = store.create_user("bob", None, false).await.unwrap();
    assert_eq!(bob.last_sign_in_at, None);
}

#[tokio::test]
async fn sessions_keep_their_sign_in_claims() {
    let Some(store) = database().await else {
        return;
    };
    let alice = user(&store, "alice").await;
    let limits = SessionLimits::default();
    store
        .create_session(b"s", SessionOwner::User(alice), Some("idp"), None, limits)
        .await
        .unwrap();
    assert_eq!(store.session_claims(b"s").await.unwrap(), None);
    let claims = serde_json::json!({"sub": "alice", "groups": ["eng"]});
    store.set_session_claims(b"s", &claims).await.unwrap();
    assert_eq!(store.session_claims(b"s").await.unwrap(), Some(claims));
    assert_eq!(store.session_claims(b"other").await.unwrap(), None);
}
