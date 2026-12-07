//! The default role rule from GitHub (design/auth.md, section 5; KIL-259).
//! A fresh server gives nobody a role, so with GitHub sign-in on, the
//! server writes a role rule for the GitHub org that owns its App into an
//! org that has never had one: the org's admins become owners, its members
//! members. It's an ordinary rule, shown and edited in the org's settings.
//!
//! Only the App's owner, never every org the App is installed on: a public
//! App can be installed by anyone on their own org. And only GitHub's
//! sign-ins (`claims.iss`): an OIDC provider may send claims of the same
//! names.

use hod_forge::{AppOwner, GitHub};

use crate::{App, Error};

/// The rule for an App `owner` on the GitHub whose identities have
/// `issuer`: an org's admins become owners and its members members; for
/// an App a user owns, that user becomes the owner.
pub fn rule_for(issuer: &str, owner: &AppOwner) -> String {
    // JSON strings are CEL string literals for anything a URL or a GitHub
    // login holds.
    let lit = |s: &str| serde_json::Value::from(s).to_string();
    let iss = lit(issuer);
    if owner.organization {
        let org = lit(&owner.login);
        format!(
            r#"claims.iss == {iss} && {org} in claims.org_roles ? (claims.org_roles[{org}] == "admin" ? "owner" : "member") : """#
        )
    } else {
        let sub = lit(&owner.id.to_string());
        format!(r#"claims.iss == {iss} && claims.sub == {sub} ? "owner" : """#)
    }
}

/// Seeds the server's org with the default rule from `github`'s App owner,
/// if people can sign in with GitHub and the org has never had a rule. The
/// rule, when it did.
pub async fn seed(app: &App, github: &GitHub) -> Result<Option<String>, Error> {
    let Some(issuer) = app.sign_in.github_issuer() else {
        return Ok(None);
    };
    if app.store.role_rule_ever_set(app.org).await? {
        return Ok(None);
    }
    let owner = github.app_owner().await?;
    if !owner.organization && owner.id == 0 {
        return Err(format!(
            "GitHub didn't give the ID of {}, who owns the App",
            owner.login
        )
        .into());
    }
    let rule = rule_for(issuer, &owner);
    super::rule::check(&rule)
        .await
        .map_err(|e| format!("the default role rule doesn't check: {e}"))?;
    if !app.store.seed_role_rule(app.org, &rule).await? {
        return Ok(None);
    }
    tracing::info!(github = %owner.login, %rule, "set the default role rule from GitHub");
    // The rule is set: a failure from here on is only logged.
    if owner.organization {
        match github.installed_on_org(&owner.login).await {
            Ok(true) => {}
            Ok(false) => tracing::warn!(
                github = %owner.login,
                "the GitHub App isn't installed on its own org: install it there, or sign-in \
                 can't see who is a member"
            ),
            Err(e) => tracing::warn!(
                github = %owner.login,
                error = %e,
                "couldn't check that the GitHub App is installed on its own org"
            ),
        }
    }
    Ok(Some(rule))
}

#[cfg(test)]
mod tests {
    use hod_auth::Role;
    use serde_json::json;

    use super::*;
    use crate::auth::rule::{check, eval};

    const GH: &str = "https://github.com";

    fn org(login: &str) -> AppOwner {
        AppOwner {
            slug: "hod".into(),
            login: login.into(),
            id: 77,
            organization: true,
        }
    }

    #[tokio::test]
    async fn an_orgs_admins_are_owners_and_members_members() {
        let rule = rule_for(GH, &org("acme"));
        check(&rule).await.unwrap();
        let gh = |roles: serde_json::Value| json!({ "iss": GH, "sub": "1", "org_roles": roles });
        assert_eq!(
            eval(&rule, &gh(json!({"acme": "admin"}))),
            Ok(Some(Role::Owner))
        );
        assert_eq!(
            eval(&rule, &gh(json!({"acme": "member", "x": "admin"}))),
            Ok(Some(Role::Member))
        );
        assert_eq!(eval(&rule, &gh(json!({"other": "admin"}))), Ok(None));
        assert_eq!(eval(&rule, &gh(json!({}))), Ok(None));
    }

    #[tokio::test]
    async fn only_githubs_sign_ins_count() {
        let rule = rule_for(GH, &org("acme"));
        // An OIDC provider sending the same claim names.
        let oidc = json!({ "iss": "https://idp.test", "sub": "1", "org_roles": {"acme": "admin"} });
        assert_eq!(eval(&rule, &oidc), Ok(None));
        // One without them at all: no role, not an error.
        assert_eq!(
            eval(&rule, &json!({ "iss": "https://idp.test", "sub": "1" })),
            Ok(None)
        );
    }

    #[tokio::test]
    async fn an_app_a_user_owns_makes_that_user_the_owner() {
        let owner = AppOwner {
            slug: "mine".into(),
            login: "octo".into(),
            id: 4242,
            organization: false,
        };
        let rule = rule_for(GH, &owner);
        check(&rule).await.unwrap();
        let who = |sub: &str| json!({ "iss": GH, "sub": sub, "org_roles": {} });
        assert_eq!(eval(&rule, &who("4242")), Ok(Some(Role::Owner)));
        assert_eq!(eval(&rule, &who("1")), Ok(None));
    }

    #[tokio::test]
    async fn names_are_quoted() {
        let rule = rule_for("https://ghe.test/\"x", &org("a\"b"));
        check(&rule).await.unwrap();
        let claims = json!({ "iss": "https://ghe.test/\"x", "org_roles": {"a\"b": "admin"} });
        assert_eq!(eval(&rule, &claims), Ok(Some(Role::Owner)));
    }
}
