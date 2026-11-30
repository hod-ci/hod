//! Personal tokens and `kiln login` codes (design/auth.md, section 6).

use std::time::Duration;

use kiln_auth::{Role, TokenRole};
use kiln_store::testing::database_with_clock;
use kiln_store::tokens::{CliCode, NewToken};
use kiln_store::{Clock, Error, OrgId, Store, UserId};

async fn member(store: &Store, org: OrgId, name: &str, role: Role) -> UserId {
    let u = store.create_user(name, None, false).await.unwrap().id;
    store.set_org_member(org, u, role).await.unwrap();
    u
}

fn new_token(org: OrgId, user: UserId, days: u32) -> NewToken<'static> {
    NewToken {
        org,
        user,
        name: "laptop",
        role: TokenRole::Run,
        days,
    }
}

#[tokio::test]
async fn tokens_work_until_they_expire_or_are_revoked() {
    let clock = Clock::test();
    let Some(store) = database_with_clock(clock.clone()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let alice = member(&store, org, "alice", Role::Owner).await;
    let bob = member(&store, org, "bob", Role::Member).await;

    let a = store
        .create_token(b"alice-1", &new_token(org, alice, 1))
        .await
        .unwrap();
    let b = store
        .create_token(b"bob-1", &new_token(org, bob, 30))
        .await
        .unwrap();
    assert_eq!(store.token_auth(b"alice-1").await.unwrap(), Some(a));
    assert_eq!(store.token_auth(b"nobody").await.unwrap(), None);

    // Listed with their last use; a user sees only their own.
    let all = store.list_tokens(org, None).await.unwrap();
    assert_eq!(all.len(), 2);
    assert!(
        all.iter()
            .all(|t| t.last_used_at.is_some() == (t.id == a.id))
    );
    let bobs = store.list_tokens(org, Some(bob)).await.unwrap();
    assert_eq!(bobs.iter().map(|t| t.id).collect::<Vec<_>>(), [b.id]);
    assert_eq!(bobs[0].user_name, "bob");
    assert_eq!(bobs[0].role, TokenRole::Run);

    // A user can't revoke someone else's; an owner (no user filter) can.
    assert!(!store.revoke_token(org, b.id, Some(alice)).await.unwrap());
    assert!(store.revoke_token(org, b.id, None).await.unwrap());
    assert_eq!(store.token_auth(b"bob-1").await.unwrap(), None);

    // A day later alice's has expired, and cleaning up removes it.
    clock.advance(Duration::from_secs(24 * 3600 + 1));
    assert_eq!(store.token_auth(b"alice-1").await.unwrap(), None);
    store.delete_expired_tokens().await.unwrap();
    assert!(store.list_tokens(org, None).await.unwrap().is_empty());
}

#[tokio::test]
async fn tokens_end_with_the_membership_or_the_user() {
    let Some(store) = database_with_clock(Clock::test()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let other = store.ensure_org("other").await.unwrap();
    let _owner = member(&store, org, "owner", Role::Owner).await;
    let alice = member(&store, org, "alice", Role::Member).await;

    // Only members get tokens, and codes.
    assert!(matches!(
        store.create_token(b"x", &new_token(other, alice, 1)).await,
        Err(Error::NotMember)
    ));
    let code = CliCode {
        org: other,
        user: alice,
        name: "laptop".into(),
        role: TokenRole::Owner,
        days: 30,
        pkce_challenge: "c".into(),
    };
    assert!(matches!(
        store.create_cli_code(b"code", &code).await,
        Err(Error::NotMember)
    ));

    store
        .create_token(b"alice-1", &new_token(org, alice, 30))
        .await
        .unwrap();
    store.set_user_disabled(alice, true).await.unwrap();
    assert_eq!(store.token_auth(b"alice-1").await.unwrap(), None);
    store.set_user_disabled(alice, false).await.unwrap();
    assert!(store.token_auth(b"alice-1").await.unwrap().is_some());

    store.remove_org_member(org, alice).await.unwrap();
    assert_eq!(store.token_auth(b"alice-1").await.unwrap(), None);
    assert!(store.list_tokens(org, None).await.unwrap().is_empty());
}

#[tokio::test]
async fn last_use_is_written_at_most_once_a_minute() {
    let clock = Clock::test();
    let Some(store) = database_with_clock(clock.clone()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let alice = member(&store, org, "alice", Role::Owner).await;
    store
        .create_token(b"t", &new_token(org, alice, 30))
        .await
        .unwrap();
    let used = async || store.list_tokens(org, None).await.unwrap()[0].last_used_at;

    store.token_auth(b"t").await.unwrap();
    let first = used().await.unwrap();
    clock.advance(Duration::from_secs(30));
    store.token_auth(b"t").await.unwrap();
    assert_eq!(used().await, Some(first));
    clock.advance(Duration::from_secs(31));
    store.token_auth(b"t").await.unwrap();
    assert!(used().await.unwrap() > first);
}

#[tokio::test]
async fn cli_codes_work_once_within_a_minute() {
    let clock = Clock::test();
    let Some(store) = database_with_clock(clock.clone()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    let alice = member(&store, org, "alice", Role::Owner).await;
    let code = CliCode {
        org,
        user: alice,
        name: "kiln on laptop".into(),
        role: TokenRole::Manage,
        days: 30,
        pkce_challenge: "challenge".into(),
    };
    store.create_cli_code(b"one", &code).await.unwrap();
    assert_eq!(
        store.take_cli_code(b"one").await.unwrap(),
        Some(code.clone())
    );
    assert_eq!(store.take_cli_code(b"one").await.unwrap(), None);

    store.create_cli_code(b"two", &code).await.unwrap();
    clock.advance(Duration::from_secs(61));
    assert_eq!(store.take_cli_code(b"two").await.unwrap(), None);
}

#[tokio::test]
async fn orgs_cap_token_lifetimes() {
    let Some(store) = database_with_clock(Clock::test()).await else {
        return;
    };
    let org = store.ensure_org("acme").await.unwrap();
    assert_eq!(store.token_max_days(org).await.unwrap(), 365);
    store.set_token_max_days(org, 90).await.unwrap();
    assert_eq!(store.token_max_days(org).await.unwrap(), 90);
}
