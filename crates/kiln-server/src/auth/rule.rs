//! An org's role rule (docs/design/auth.md, section 5): CEL over a
//! sign-in's `claims`, giving the role the org grants: `"owner"`,
//! `"member"`, `"viewer"`, or `""` for none. It is checked when saved and
//! evaluated at every sign-in.

use std::sync::LazyLock;

use kiln_auth::Role;
use kiln_cel::{Activation, Decl, Evaluator, Outcome, Value};

/// The longest rule accepted.
const MAX_LEN: usize = 4096;

/// Why a rule doesn't check or didn't evaluate: for its author, or the
/// server's log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub(crate) struct RuleError(String);

impl From<String> for RuleError {
    fn from(s: String) -> Self {
        RuleError(s)
    }
}

impl From<&str> for RuleError {
    fn from(s: &str) -> Self {
        RuleError(s.into())
    }
}

static EVALUATOR: LazyLock<Evaluator> = LazyLock::new(Evaluator::new);

/// Ok if `rule` is a CEL expression over `claims` that gives a string;
/// else why not. Its cost isn't checked: claims' sizes are unknown, so
/// cel-go estimates any comprehension as unbounded. The evaluator's
/// deadline and iteration limit bound it instead, and only org owners
/// write rules.
pub(crate) async fn check(rule: &str) -> Result<(), RuleError> {
    if rule.trim().is_empty() {
        return Err("the rule is empty: remove it instead".into());
    }
    if rule.len() > MAX_LEN {
        return Err(format!("the rule is longer than {MAX_LEN} bytes").into());
    }
    let source = rule.to_string();
    let checked = crate::trigger::with_checker(move |c| {
        c.check(&source, &[Decl::new("claims", "map(string, dyn)")])
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())?;
    if let Some(issue) = checked.issues.first() {
        return Err(format!("at {}: {}", issue.offset, issue.message).into());
    }
    match checked.result_type.as_deref() {
        Some("string" | "dyn") => {}
        Some(t) => {
            return Err(format!(
                "the rule gives a {t}: want a string, \"owner\", \"member\", \"viewer\" or \"\""
            )
            .into());
        }
        None => return Err("the rule has no type".into()),
    }
    Ok(())
}

/// The role `rule` gives a sign-in with `claims` (a JSON object): `None`
/// for `""`. A missing claim, a wrong type or an unknown role is an error.
pub(crate) fn eval(rule: &str, claims: &serde_json::Value) -> Result<Option<Role>, RuleError> {
    let act = Activation::new().set("claims", kiln_cel::from_json(claims));
    match EVALUATOR.eval(rule, &act).map_err(|e| e.to_string())? {
        Outcome::Value(Value::String(s)) if s.is_empty() => Ok(None),
        Outcome::Value(Value::String(s)) => s.parse().map(Some).map_err(|_| {
            format!("the rule gave {s:?}: want \"owner\", \"member\", \"viewer\" or \"\"").into()
        }),
        Outcome::Value(v) => {
            Err(format!("the rule gave {}, not a string", kiln_cel::display(&v)).into())
        }
        Outcome::Unknown => Err("the rule depends on something unknown".into()),
    }
}

/// Whether `rule` may read `claims.teams`, which costs GitHub calls to
/// fill in. Any mention of `teams` counts.
pub(crate) fn reads_teams(rule: &str) -> bool {
    rule.contains("teams")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const RULE: &str =
        r#""platform" in claims.groups ? "owner" : "eng" in claims.groups ? "member" : """#;

    #[test]
    fn rules_give_roles() {
        let groups = |g: &[&str]| json!({ "sub": "1", "groups": g });
        assert_eq!(eval(RULE, &groups(&["platform"])), Ok(Some(Role::Owner)));
        assert_eq!(eval(RULE, &groups(&["eng", "x"])), Ok(Some(Role::Member)));
        assert_eq!(eval(RULE, &groups(&[])), Ok(None));
        let e = eval(RULE, &json!({ "sub": "1" })).unwrap_err().to_string();
        assert!(e.contains("groups"), "{e}");
        let e = eval(r#""admin""#, &json!({})).unwrap_err().to_string();
        assert!(e.contains("\"admin\""), "{e}");
        let e = eval("1", &json!({})).unwrap_err().to_string();
        assert!(e.contains("not a string"), "{e}");
        assert_eq!(
            eval(
                r#"claims.orgs.exists(o, o == "acme") ? "viewer" : """#,
                &json!({ "orgs": ["acme"] })
            ),
            Ok(Some(Role::Viewer))
        );
        assert!(reads_teams(r#""acme/sre" in claims.teams ? "owner" : """#));
        assert!(!reads_teams(RULE));
    }

    #[tokio::test]
    async fn rules_are_checked_when_saved() {
        check(RULE).await.unwrap();
        check(r#"has(claims.email) && claims.email.endsWith("@acme.com") ? "viewer" : """#)
            .await
            .unwrap();
        let e = check("claims.groups.size() > 0")
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("bool"), "{e}");
        let e = check("\"owner\" +").await.unwrap_err().to_string();
        assert!(e.starts_with("at "), "{e}");
        let e = check("vars.x").await.unwrap_err().to_string();
        assert!(e.contains("vars"), "{e}");
        assert!(check(" ").await.is_err());
    }
}
