//! Stored secrets (design/secrets.md, section 4): rows hold sealed
//! values only; versions count up; the audit trail outlives a secret.

use hod_store::secrets::{PutOutcome, PutSecret, Release, Sealed, next_version};
use hod_store::testing::database;
use hod_store::{OrgId, Store};
use uuid::Uuid;

fn sealed(kek: &str, tag: u8) -> Sealed {
    Sealed {
        format: 1,
        kek_id: kek.into(),
        wrapped_key: vec![tag; 60],
        ciphertext: vec![tag; 40],
    }
}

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

async fn put(
    store: &Store,
    org: OrgId,
    project: Option<Uuid>,
    name: &str,
    expected: Option<i32>,
    tag: u8,
) -> PutOutcome {
    store
        .put_secret(
            org,
            PutSecret {
                project_id: project,
                name: name.into(),
                expected,
                sealed: sealed("k1", tag),
                rule: None,
                components: None,
                pins: None,
                by: "admin".into(),
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn values_are_created_replaced_and_versioned() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    let p = Some(project);
    assert_eq!(store.secret_version(org, p, "TOKEN").await.unwrap(), None);
    assert_eq!(
        put(&store, org, p, "TOKEN", None, 1).await,
        PutOutcome::Created
    );
    // Creating again loses: it exists now.
    assert_eq!(
        put(&store, org, p, "TOKEN", None, 2).await,
        PutOutcome::Conflict
    );
    assert_eq!(
        store.secret_version(org, p, "TOKEN").await.unwrap(),
        Some(1)
    );
    // Replacing at the version read wins once; a stale version loses.
    assert_eq!(
        put(&store, org, p, "TOKEN", Some(1), 3).await,
        PutOutcome::Replaced
    );
    assert_eq!(
        put(&store, org, p, "TOKEN", Some(1), 4).await,
        PutOutcome::Conflict
    );
    let row = store.sealed_secret(org, p, "TOKEN").await.unwrap().unwrap();
    assert_eq!(row.version, 2);
    assert_eq!(row.version, next_version(Some(1)));
    assert_eq!(row.sealed, sealed("k1", 3));
    // Replacing a secret that doesn't exist loses too.
    assert_eq!(
        put(&store, org, p, "OTHER", Some(1), 5).await,
        PutOutcome::Conflict
    );
}

#[tokio::test]
async fn org_and_project_scopes_are_separate() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    let other = store
        .ensure_project(
            org,
            hod_store::RepoIdentity::Url("https://git.test/acme/web"),
            "web",
            "main",
        )
        .await
        .unwrap()
        .0
        .id;
    assert_eq!(
        put(&store, org, None, "TOKEN", None, 1).await,
        PutOutcome::Created
    );
    // One org-wide secret per name: NULL projects aren't distinct.
    assert_eq!(
        put(&store, org, None, "TOKEN", None, 2).await,
        PutOutcome::Conflict
    );
    assert_eq!(
        put(&store, org, Some(project), "TOKEN", None, 3).await,
        PutOutcome::Created
    );
    assert_eq!(
        put(&store, org, Some(other), "WEB_ONLY", None, 4).await,
        PutOutcome::Created
    );
    let names = |v: Vec<hod_store::secrets::Secret>| {
        v.into_iter()
            .map(|s| format!("{}/{}", s.project.unwrap_or_default(), s.name))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        names(store.list_secrets(org, None).await.unwrap()),
        ["/TOKEN", "app/TOKEN", "web/WEB_ONLY"]
    );
    // A project sees its own and the org's.
    assert_eq!(
        names(store.list_secrets(org, Some(project)).await.unwrap()),
        ["/TOKEN", "app/TOKEN"]
    );
    // Rules change without the value.
    assert!(
        store
            .update_secret_rule(org, None, "TOKEN", "event.is_default_branch", "ops")
            .await
            .unwrap()
    );
    let s = store.get_secret(org, None, "TOKEN").await.unwrap().unwrap();
    assert_eq!(s.rule, "event.is_default_branch");
    assert_eq!((s.version, s.updated_by.as_str()), (1, "ops"));
    assert!(
        !store
            .update_secret_rule(org, None, "MISSING", "true", "ops")
            .await
            .unwrap()
    );
    // Deleting the org's leaves the project's.
    assert!(store.delete_secret(org, None, "TOKEN").await.unwrap());
    assert!(!store.delete_secret(org, None, "TOKEN").await.unwrap());
    assert!(
        store
            .get_secret(org, Some(project), "TOKEN")
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn rotation_finds_and_rewraps_other_keys() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    for (i, name) in ["A", "B", "C"].into_iter().enumerate() {
        store
            .put_secret(
                org,
                PutSecret {
                    project_id: Some(project),
                    name: name.into(),
                    expected: None,
                    sealed: sealed(if i == 1 { "new" } else { "old" }, 1),
                    rule: None,
                    components: None,
                    pins: None,
                    by: "admin".into(),
                },
            )
            .await
            .unwrap();
    }
    assert_eq!(
        store.secret_kek_counts().await.unwrap(),
        [("new".to_string(), 1), ("old".to_string(), 2)]
    );
    let first = store.secrets_not_under("new", None, 1).await.unwrap();
    assert_eq!(first.len(), 1);
    let rest = store
        .secrets_not_under("new", Some((first[0].org, first[0].id)), 10)
        .await
        .unwrap();
    assert_eq!(rest.len(), 1);
    assert_ne!(first[0].id, rest[0].id);
    assert!(
        store
            .rewrap_secret(&first[0], "new", &[9; 60])
            .await
            .unwrap()
    );
    // A row read before a change isn't rewrapped over it.
    assert!(
        !store
            .rewrap_secret(&first[0], "new", &[9; 60])
            .await
            .unwrap()
    );
    let after = store
        .sealed_secret(org, Some(project), &first[0].name)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after.sealed.kek_id, "new");
    assert_eq!(after.sealed.wrapped_key, vec![9; 60]);
    assert_eq!(after.sealed.ciphertext, first[0].sealed.ciphertext);
    assert_eq!(
        store.secret_kek_counts().await.unwrap(),
        [("new".to_string(), 2), ("old".to_string(), 1)]
    );
}

#[tokio::test]
async fn releases_outlive_the_secret() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    put(&store, org, Some(project), "TOKEN", None, 1).await;
    let mut tx = store.begin(org).await.unwrap();
    let (run, _) = tx
        .create_run(hod_store::NewRun {
            project_id: project,
            trigger: "push".into(),
            sha: "a".repeat(40),
            git_ref: "refs/heads/main".into(),
            event: vec![],
            pipeline_ir: vec![],
            group: None,
            actor_user: None,
            title: String::new(),
            actor: String::new(),
            jobs: vec![hod_store::NewJob {
                name: "publish".into(),
                ..Default::default()
            }],
        })
        .await
        .unwrap();
    let job = tx.jobs(run).await.unwrap()[0].id;
    tx.commit().await.unwrap();
    let release = Release {
        job_id: job,
        attempt: 2,
        step: 2,
        project_id: Some(project),
        secret_name: "TOKEN".into(),
        version: 1,
    };
    store.record_secret_release(org, &release).await.unwrap();
    assert!(
        store
            .delete_secret(org, Some(project), "TOKEN")
            .await
            .unwrap()
    );
    assert_eq!(store.secret_releases(org, job).await.unwrap(), [release]);
}

#[tokio::test]
async fn a_job_finds_its_projects_secret_before_the_orgs() {
    let Some(store) = database().await else {
        return;
    };
    let (org, project) = setup(&store).await;
    assert!(
        store
            .find_secret(org, project, "TOKEN")
            .await
            .unwrap()
            .is_none()
    );
    put(&store, org, None, "TOKEN", None, 1).await;
    let found = store
        .find_secret(org, project, "TOKEN")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((found.project_id, found.sealed), (None, sealed("k1", 1)));
    put(&store, org, Some(project), "TOKEN", None, 2).await;
    assert!(
        store
            .update_secret_rule(
                org,
                Some(project),
                "TOKEN",
                "event.is_default_branch",
                "admin"
            )
            .await
            .unwrap()
    );
    let found = store
        .find_secret(org, project, "TOKEN")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.project_id, Some(project));
    assert_eq!(found.sealed, sealed("k1", 2));
    assert_eq!(found.rule, "event.is_default_branch");
}
