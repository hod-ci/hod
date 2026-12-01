use super::*;

fn secret(project: Option<&str>, name: &str, rule: &str) -> Secret {
    Secret {
        name: name.into(),
        project: project.map(Into::into),
        rule: rule.into(),
        version: 2,
        created_by: "admin".into(),
        updated_by: "admin".into(),
        created_at: OffsetDateTime::UNIX_EPOCH,
        updated_at: OffsetDateTime::UNIX_EPOCH,
    }
}

#[test]
fn the_list_shows_which_secret_a_project_gets() {
    let now = OffsetDateTime::UNIX_EPOCH + time::Duration::minutes(3);
    let list = [
        secret(None, "NPM_TOKEN", ""),
        secret(None, "SLACK_TOKEN", "event.is_default_branch"),
        secret(Some("app"), "NPM_TOKEN", ""),
    ];
    let out = show_list(&list, Some("app"), now);
    assert!(out.contains("(org, hidden by the project's)"), "{out}");
    assert!(out.contains("event.is_default_branch"), "{out}");
    assert!(out.contains("3m00s ago"), "{out}");
    // The whole org's: nothing is hidden.
    assert!(!show_list(&list, None, now).contains("hidden"));
    assert_eq!(show_list(&[], None, now), "no secrets\n");
    assert_eq!(label(&list[0]), "NPM_TOKEN (org-wide)");
    assert_eq!(label(&list[2]), "app/NPM_TOKEN");
}

#[test]
fn values_never_print() {
    let v = SecretValue::new("npm_0123456789".into());
    assert_eq!(format!("{v:?}"), "[REDACTED]");
    let set = SetSecret {
        value: v,
        rule: None,
        components: None,
    };
    assert!(!format!("{set:?}").contains("npm_"));
}
