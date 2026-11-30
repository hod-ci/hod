//! Sign-in: attempts, identities, role rules and config admins
//! (design/auth.md, section 5).

use kiln_auth::Role;
use kiln_store::testing::database;
use kiln_store::{Error, LoginAttempt, SignedInIdentity, Store, UserId};

fn okta<'a>(subject: &'a str, name: &'a str) -> SignedInIdentity<'a> {
    SignedInIdentity {
        issuer: "https://idp.test",
        subject,
        login: name,
        name,
        email: Some("a@example.com"),
        config_admin: false,
    }
}

async fn signed_in(store: &Store, subject: &str) -> UserId {
    store
        .sign_in_user(&okta(subject, subject))
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn an_attempt_works_once_from_its_own_browser() {
    let Some(store) = database().await else {
        return;
    };
    let attempt = LoginAttempt {
        provider: "okta".into(),
        pkce_verifier: "v".into(),
        nonce: "n".into(),
        return_to: "/acme".into(),
        reauth: true,
    };
    store
        .create_login_attempt(b"state", b"browser", &attempt)
        .await
        .unwrap();
    // Another browser's callback uses it up without signing in.
    assert_eq!(
        store.take_login_attempt(b"state", b"other").await.unwrap(),
        None
    );
    assert_eq!(
        store
            .take_login_attempt(b"state", b"browser")
            .await
            .unwrap(),
        None
    );

    store
        .create_login_attempt(b"state2", b"browser", &attempt)
        .await
        .unwrap();
    assert_eq!(
        store
            .take_login_attempt(b"state2", b"browser")
            .await
            .unwrap()
            .map(|(a, _)| a),
        Some(attempt.clone())
    );
    assert_eq!(
        store
            .take_login_attempt(b"state2", b"browser")
            .await
            .unwrap(),
        None
    );
    store
        .delete_expired_sessions(kiln_store::sessions::SessionLimits::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn identities_find_the_same_user_and_update_it() {
    let Some(store) = database().await else {
        return;
    };
    let a = store.sign_in_user(&okta("00u1", "Alice")).await.unwrap();
    assert_eq!(a.name, "Alice");
    let mut again = okta("00u1", "Alice Smith");
    again.email = None;
    again.config_admin = true;
    let b = store.sign_in_user(&again).await.unwrap();
    assert_eq!(b.id, a.id);
    assert_eq!(b.name, "Alice Smith");
    assert_eq!(
        b.email.as_deref(),
        Some("a@example.com"),
        "kept when not given"
    );
    assert!(b.is_server_admin());
    // Another subject, or the same subject at another issuer, is someone else.
    assert_ne!(signed_in(&store, "00u2").await, a.id);
    let mut other = okta("00u1", "Mallory");
    other.issuer = "https://other.test";
    assert_ne!(store.sign_in_user(&other).await.unwrap().id, a.id);

    assert_eq!(
        store
            .user_by_identity("https://idp.test/", "00u1")
            .await
            .unwrap(),
        Some(a.id)
    );
    assert_eq!(
        store
            .user_by_identity("https://idp.test", "x")
            .await
            .unwrap(),
        None
    );

    // Racing first sign-ins of one identity make one user.
    let race = okta("race", "r");
    let (x, y) = tokio::join!(store.sign_in_user(&race), store.sign_in_user(&race));
    assert_eq!(x.unwrap().id, y.unwrap().id);
}

#[tokio::test]
async fn config_admins_follow_the_list() {
    let Some(store) = database().await else {
        return;
    };
    let a = signed_in(&store, "a").await;
    let b = signed_in(&store, "b").await;
    let list = |s: &[&str]| {
        s.iter()
            .map(|s| ("https://idp.test".to_string(), s.to_string()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        store.reconcile_config_admins(&list(&["a"])).await.unwrap(),
        1
    );
    assert!(store.user(a).await.unwrap().unwrap().is_server_admin());
    assert!(!store.user(b).await.unwrap().unwrap().is_server_admin());
    assert_eq!(
        store.reconcile_config_admins(&list(&["a"])).await.unwrap(),
        0
    );
    store.reconcile_config_admins(&list(&["b"])).await.unwrap();
    assert!(!store.user(a).await.unwrap().unwrap().is_server_admin());
    let org = store.ensure_org("acme").await.unwrap();
    assert!(store.grants(org, None, Some(b)).await.unwrap().server_admin);
    store.reconcile_config_admins(&[]).await.unwrap();
    assert!(!store.grants(org, None, Some(b)).await.unwrap().server_admin);
}

#[tokio::test]
async fn the_rule_changes_only_its_own_roles() {
    let Some(store) = database().await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    assert_eq!(store.role_rule(org).await.unwrap(), None);
    store.set_role_rule(org, Some("\"member\"")).await.unwrap();
    let rules = store.orgs_with_rules().await.unwrap();
    assert_eq!((rules[0].org, rules[0].rule.as_str()), (org, "\"member\""));

    let role = |u| {
        let store = store.clone();
        async move { store.grants(org, None, Some(u)).await.unwrap().org_role }
    };
    let owner = signed_in(&store, "owner").await;
    store.set_org_member(org, owner, Role::Owner).await.unwrap();

    // A rule-only member: added, changed, removed.
    let a = signed_in(&store, "a").await;
    assert!(
        store
            .set_rule_role(org, a, Some(Role::Member))
            .await
            .unwrap()
    );
    assert!(
        !store
            .set_rule_role(org, a, Some(Role::Member))
            .await
            .unwrap()
    );
    assert_eq!(role(a).await, Some(Role::Member));
    assert_eq!(store.org_members(org).await.unwrap()[0].source, "rule");
    store
        .set_rule_role(org, a, Some(Role::Viewer))
        .await
        .unwrap();
    assert_eq!(role(a).await, Some(Role::Viewer));
    store.set_rule_role(org, a, None).await.unwrap();
    assert_eq!(role(a).await, None);

    // A manual grant stays; the member gets the higher role.
    let b = signed_in(&store, "b").await;
    store.set_org_member(org, b, Role::Member).await.unwrap();
    store
        .set_rule_role(org, b, Some(Role::Viewer))
        .await
        .unwrap();
    assert_eq!(role(b).await, Some(Role::Member));
    store
        .set_rule_role(org, b, Some(Role::Owner))
        .await
        .unwrap();
    assert_eq!(role(b).await, Some(Role::Owner));
    store.set_rule_role(org, b, None).await.unwrap();
    assert_eq!(role(b).await, Some(Role::Member));

    // A manual grant over a rule row keeps the rule's role as the rule's.
    let c = signed_in(&store, "c").await;
    store
        .set_rule_role(org, c, Some(Role::Owner))
        .await
        .unwrap();
    store.set_org_member(org, c, Role::Viewer).await.unwrap();
    assert_eq!(role(c).await, Some(Role::Owner));
    store.set_rule_role(org, c, None).await.unwrap();
    assert_eq!(role(c).await, Some(Role::Viewer));

    // The rule can't take away the last owner.
    store.remove_org_member(org, b).await.unwrap();
    let solo = store.ensure_org("solo").await.unwrap();
    let d = signed_in(&store, "d").await;
    store
        .set_rule_role(solo, d, Some(Role::Owner))
        .await
        .unwrap();
    assert!(matches!(
        store.set_rule_role(solo, d, None).await,
        Err(Error::LastOwner)
    ));
    assert!(matches!(
        store.set_rule_role(solo, d, Some(Role::Member)).await,
        Err(Error::LastOwner)
    ));
    store.set_role_rule(org, None).await.unwrap();
    assert!(store.orgs_with_rules().await.unwrap().is_empty());
}
