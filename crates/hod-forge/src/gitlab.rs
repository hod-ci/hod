//! GitLab (gitlab.com and self-managed, design/forges.md section 9):
//! webhooks signed per the Standard Webhooks spec or carrying a secret
//! token, and the commit status API. Payload shapes are GitLab's webhook
//! events page (docs.gitlab.com/user/project/integrations/webhook_events),
//! checked against payloads a real GitLab sent (tests/fixtures/gitlab).

use hod_api::Chain;
use std::time::{Duration, SystemTime};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use buffa::MessageField;
use hmac::Mac as _;
use hod_proto::hod::v1 as ir;
use secrecy::{ExposeSecret, SecretBox, SecretString};
use serde::Deserialize;
use subtle::ConstantTimeEq;

use crate::{
    BoxFuture, CommitStatus, DiffBase, Forge, ForgeInfo, ForgeRepo, ForgeSetup, HeaderMap, Hook,
    HookRun, RepoRef, StatusError, StatusState, WebhookError, checked_delivery_id, header,
    hmac_sha256, is_zero_sha, retryable, short_sha, truncate,
};

/// GitLab's limit on a commit status's description.
const MAX_DESCRIPTION: usize = 255;
/// How far a signed webhook's `webhook-timestamp` may be from now, either
/// way, before it is refused as a replay (Standard Webhooks' default).
pub const SIGNATURE_TOLERANCE: Duration = Duration::from_secs(5 * 60);

/// A GitLab instance: its URL, an API token for commit statuses and git,
/// and how its webhooks prove they come from it.
pub struct GitLab {
    url: String,
    token: SecretString,
    /// The webhook's secret token, sent back in `X-Gitlab-Token`.
    secret: Option<SecretString>,
    /// The webhook's signing token, decoded (`whsec_<base64>`).
    signing_key: Option<SecretBox<Vec<u8>>>,
    http: reqwest::Client,
}

impl std::fmt::Debug for GitLab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitLab")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

/// Why a GitLab can't be configured.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ConfigError(pub String);

impl GitLab {
    /// A GitLab at `url` (such as `https://gitlab.com`) with an API token.
    /// Its webhooks carry `secret` in `X-Gitlab-Token`, or are signed with
    /// `signing_token` (`whsec_<base64>`), or both; at least one is needed.
    pub fn new(
        url: &str,
        token: &str,
        secret: Option<&str>,
        signing_token: Option<&str>,
    ) -> Result<GitLab, ConfigError> {
        let secret = secret.filter(|s| !s.is_empty());
        let signing_token = signing_token.filter(|s| !s.is_empty());
        if secret.is_none() && signing_token.is_none() {
            return Err(ConfigError(
                "GitLab webhooks need a secret token or a signing token".into(),
            ));
        }
        let signing_key = signing_token
            .map(|t| {
                let b64 = t.strip_prefix("whsec_").ok_or_else(|| {
                    ConfigError("a GitLab signing token starts with whsec_".into())
                })?;
                let key = BASE64.decode(b64).map_err(|_| {
                    ConfigError("a GitLab signing token is whsec_ and base64".into())
                })?;
                if key.len() < 24 {
                    return Err(ConfigError(
                        "a GitLab signing token's key must be at least 24 bytes".into(),
                    ));
                }
                Ok(SecretBox::new(Box::new(key)))
            })
            .transpose()?;
        Ok(GitLab {
            url: url.trim_end_matches('/').to_string(),
            token: token.into(),
            secret: secret.map(Into::into),
            signing_key,
            http: crate::http_client(),
        })
    }

    /// The forge's URL, without a trailing slash.
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Whether webhooks are checked only by the plain secret token, which
    /// GitLab no longer recommends: the server warns at startup.
    pub fn token_only(&self) -> bool {
        self.signing_key.is_none()
    }

    fn api(&self, path: &str) -> String {
        format!("{}/api/v4/{path}", self.url)
    }
}

/// The `webhook-signature` value GitLab sends for a delivery signed with
/// `key` (the signing token's decoded bytes): `v1,` and the base64
/// HMAC-SHA256 of `{id}.{timestamp}.{body}` (Standard Webhooks).
pub fn signature(key: &[u8], id: &str, timestamp: &str, body: &[u8]) -> String {
    let mac = mac(key, id, timestamp, body);
    format!("v1,{}", BASE64.encode(mac.finalize().into_bytes()))
}

fn mac(key: &[u8], id: &str, timestamp: &str, body: &[u8]) -> hmac::Hmac<sha2::Sha256> {
    hmac_sha256(
        key,
        &[id.as_bytes(), b".", timestamp.as_bytes(), b".", body],
    )
}

impl GitLab {
    fn verify_signature(
        &self,
        key: &[u8],
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<(), WebhookError> {
        let sig = |m: &str| Err(WebhookError::Signature(m.into()));
        let Some(got) = header(headers, "webhook-signature") else {
            return sig("no webhook-signature: set the webhook's signing token");
        };
        let (Some(id), Some(ts)) = (
            header(headers, "webhook-id"),
            header(headers, "webhook-timestamp"),
        ) else {
            return sig("a signed webhook needs webhook-id and webhook-timestamp");
        };
        let Ok(secs) = ts.parse::<u64>() else {
            return sig("malformed webhook-timestamp");
        };
        // A time too far ahead for SystemTime is off by more than the
        // tolerance too; the header is checked before the signature, so
        // anyone can send one.
        let skew = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(secs))
            .map(|sent| match SystemTime::now().duration_since(sent) {
                Ok(d) => d,
                Err(e) => e.duration(),
            });
        if skew.is_none_or(|s| s > SIGNATURE_TOLERANCE) {
            return sig(
                "webhook-timestamp is more than 5 minutes off: a replay, or a clock that is wrong",
            );
        }
        let want = mac(key, id, ts, body);
        let matches = got.split(' ').any(|entry| {
            entry
                .strip_prefix("v1,")
                .and_then(|b64| BASE64.decode(b64).ok())
                .is_some_and(|g| want.clone().verify_slice(&g).is_ok())
        });
        if matches {
            Ok(())
        } else {
            sig("the signature doesn't match: is the webhook's signing token Hod's?")
        }
    }
}

impl Forge for GitLab {
    fn kind(&self) -> &'static str {
        "gitlab"
    }

    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError> {
        if let Some(key) = &self.signing_key {
            self.verify_signature(key.expose_secret(), headers, body)?;
        }
        if let Some(secret) = &self.secret {
            let Some(got) = header(headers, "x-gitlab-token") else {
                return Err(WebhookError::Signature(
                    "no X-Gitlab-Token: set the webhook's secret token".into(),
                ));
            };
            if !bool::from(secret.expose_secret().as_bytes().ct_eq(got.as_bytes())) {
                return Err(WebhookError::Signature(
                    "the secret token doesn't match: is the webhook's secret token Hod's?".into(),
                ));
            }
        }
        Ok(())
    }

    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        // The same across retries and "Resend Request", so a resend is a
        // repeat, not a new run.
        let id = header(headers, "webhook-id")
            .or_else(|| header(headers, "idempotency-key"))
            .ok_or_else(|| {
                WebhookError::Invalid("no webhook-id or Idempotency-Key header".into())
            })?;
        checked_delivery_id(id, "webhook-id")
    }

    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        // `Push Hook`, `Tag Push Hook`, `Merge Request Hook`: stored as
        // `push`, `tag_push`, `merge_request`.
        let name = header(headers, "x-gitlab-event")
            .ok_or_else(|| WebhookError::Invalid("no X-Gitlab-Event header".into()))?;
        let name = name.strip_suffix(" Hook").unwrap_or(name);
        if name.len() > 60 {
            return Err(WebhookError::Invalid("malformed X-Gitlab-Event".into()));
        }
        Ok(name.to_ascii_lowercase().replace(' ', "_"))
    }

    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError> {
        let invalid = |e: serde_json::Error| WebhookError::Invalid(format!("{event} payload: {e}"));
        match event {
            "push" | "tag_push" => convert_push(serde_json::from_slice(body).map_err(invalid)?),
            "merge_request" => {
                convert_merge_request(serde_json::from_slice(body).map_err(invalid)?)
            }
            other => Ok(Hook::Ignore(format!("{other} events don't start runs"))),
        }
    }

    fn proxies_git(&self) -> bool {
        true
    }

    fn identity_issuer(&self) -> Option<&str> {
        Some(&self.url)
    }

    fn git_auth<'a>(
        &'a self,
        _repo: &'a RepoRef,
    ) -> BoxFuture<'a, Result<Option<crate::GitAuth>, StatusError>> {
        // Any username will do; the token is the password.
        let basic = BASE64.encode(format!("hod:{}", self.token.expose_secret()));
        let auth = crate::GitAuth {
            url: self.url.clone(),
            authorization: format!("Basic {basic}"),
        };
        Box::pin(async move { Ok(Some(auth)) })
    }

    fn repo_for_url(&self, url: &str) -> Option<RepoRef> {
        RepoRef::parse_nested(crate::repo_path(&self.url, url)?)
    }

    fn repository<'a>(
        &'a self,
        name: &'a RepoRef,
        id: Option<i64>,
    ) -> BoxFuture<'a, Result<Option<ForgeRepo>, StatusError>> {
        Box::pin(async move {
            let project = match id {
                Some(id) => id.to_string(),
                None => project_id(name),
            };
            let r = self
                .http
                .get(self.api(&format!("projects/{project}")))
                .header("private-token", self.token.expose_secret())
                .send()
                .await
                .map_err(|e| StatusError {
                    retryable: true,
                    message: format!("reading {name} on {}: {}", self.url, Chain(&e)),
                })?;
            let code = r.status();
            if code == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if !code.is_success() {
                let text = r.text().await.unwrap_or_default();
                return Err(StatusError {
                    retryable: retryable(code),
                    message: format!(
                        "{} {} reading {name}: {}",
                        code.as_u16(),
                        code.canonical_reason().unwrap_or(""),
                        truncate(text.trim(), 200)
                    ),
                });
            }
            let bad = |e: &dyn std::fmt::Display| StatusError {
                retryable: false,
                message: format!("GitLab's answer isn't a project: {e}"),
            };
            let found: Project = r.json().await.map_err(|e| bad(&e))?;
            forge_repo(&found).map(Some).map_err(|e| bad(&e))
        })
    }

    fn set_status<'a>(
        &'a self,
        repo: &'a RepoRef,
        sha: &'a str,
        status: &'a CommitStatus,
        _prev: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<String>, StatusError>> {
        Box::pin(async move {
            let state = match status.state {
                StatusState::Pending if status.started_at.is_some() => "running",
                StatusState::Pending => "pending",
                StatusState::Success => "success",
                StatusState::Failure | StatusState::Error | StatusState::TimedOut => "failed",
                StatusState::Cancelled => "canceled",
                StatusState::Skipped => "skipped",
            };
            let mut body = serde_json::json!({
                "state": state,
                "name": status.context,
                "description": truncate(&status.description, MAX_DESCRIPTION),
            });
            if !status.target_url.is_empty() {
                body["target_url"] = truncate(&status.target_url, 255).into();
            }
            let url = self.api(&format!("projects/{}/statuses/{sha}", project_id(repo)));
            let r = self
                .http
                .post(&url)
                .header("private-token", self.token.expose_secret())
                .json(&body)
                .send()
                .await
                .map_err(|e| StatusError {
                    retryable: true,
                    message: format!("posting a status to {}: {}", self.url, Chain(&e)),
                })?;
            let code = r.status();
            if code.is_success() {
                return Ok(None);
            }
            let text = r.text().await.unwrap_or_default();
            // Posting a status in the state it already has: GitLab refuses
            // the transition, and there is nothing to change.
            if code.as_u16() == 400 && text.contains("Cannot transition status") {
                return Ok(None);
            }
            Err(StatusError {
                // And 409: another update of this commit is in progress.
                retryable: retryable(code) || code.as_u16() == 409,
                message: format!(
                    "{} {} for {repo}@{}: {}",
                    code.as_u16(),
                    code.canonical_reason().unwrap_or(""),
                    short_sha(sha),
                    truncate(text.trim(), 200)
                ),
            })
        })
    }

    fn setup(&self) -> BoxFuture<'_, Result<ForgeSetup, StatusError>> {
        let mut auth = Vec::new();
        if self.signing_key.is_some() {
            auth.push("signing_token");
        }
        if self.secret.is_some() {
            auth.push("secret_token");
        }
        let setup = ForgeSetup::Webhook {
            url: self.url.clone(),
            events: vec!["push", "tag_push", "merge_request"],
            auth,
        };
        Box::pin(async move { Ok(setup) })
    }

    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>> {
        Box::pin(async move {
            let get = |path: &str| {
                self.http
                    .get(self.api(path))
                    .header("private-token", self.token.expose_secret())
                    .send()
            };
            let err = |retryable, m: String| StatusError {
                retryable,
                message: m,
            };
            #[derive(Deserialize)]
            struct Version {
                version: String,
            }
            #[derive(Deserialize)]
            struct Me {
                username: String,
            }
            let me = get("user")
                .await
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?;
            if !me.status().is_success() {
                return Err(err(
                    true,
                    format!(
                        "{} refused Hod's token ({}): check HOD_GITLAB_TOKEN",
                        self.url,
                        me.status()
                    ),
                ));
            }
            let me: Me = me
                .json()
                .await
                .map_err(|e| err(false, format!("{}/api/v4/user: {}", self.url, Chain(&e))))?;
            let v: Version = get("version")
                .await
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?
                .error_for_status()
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?
                .json()
                .await
                .map_err(|e| err(false, format!("{}/api/v4/version: {}", self.url, Chain(&e))))?;
            Ok(ForgeInfo {
                version: v.version,
                user: me.username,
            })
        })
    }
}

/// A project's ID in API paths: its URL-encoded path.
fn project_id(repo: &RepoRef) -> String {
    format!("{}%2F{}", repo.owner.replace('/', "%2F"), repo.name)
}

// --- Payloads: only the fields Hod reads. ---

#[derive(Deserialize)]
struct PushPayload {
    #[serde(rename = "ref")]
    git_ref: String,
    #[serde(default)]
    before: String,
    after: String,
    #[serde(default)]
    commits: Vec<PayloadCommit>,
    #[serde(default)]
    user_username: String,
    #[serde(default)]
    user_id: i64,
    project: Project,
}

#[derive(Deserialize)]
struct PayloadCommit {
    #[serde(default)]
    message: String,
}

/// A project, in webhooks and in the API (which names its clone URL
/// `http_url_to_repo`).
#[derive(Deserialize)]
struct Project {
    id: i64,
    path_with_namespace: String,
    #[serde(default)]
    default_branch: String,
    #[serde(alias = "http_url_to_repo")]
    git_http_url: String,
}

#[derive(Deserialize)]
struct User {
    #[serde(default)]
    username: String,
    #[serde(default)]
    id: i64,
}

#[derive(Deserialize)]
struct MergeRequestPayload {
    user: Option<User>,
    project: Project,
    object_attributes: MergeRequest,
    #[serde(default)]
    labels: Vec<Label>,
}

#[derive(Deserialize)]
struct MergeRequest {
    iid: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    action: String,
    /// Only on an `update` that changed the code.
    #[serde(default)]
    oldrev: Option<String>,
    source_branch: String,
    target_branch: String,
    source_project_id: i64,
    target_project_id: i64,
    #[serde(default)]
    draft: bool,
    last_commit: Commit,
}

#[derive(Deserialize)]
struct Commit {
    id: String,
}

#[derive(Deserialize)]
struct Label {
    title: String,
}

fn forge_repo(p: &Project) -> Result<ForgeRepo, WebhookError> {
    let name = RepoRef::parse_nested(&p.path_with_namespace).ok_or_else(|| {
        WebhookError::Invalid(format!(
            "project path {:?} isn't namespace/name",
            p.path_with_namespace
        ))
    })?;
    Ok(ForgeRepo {
        id: p.id,
        name,
        clone_url: p.git_http_url.clone(),
        default_branch: p.default_branch.clone(),
    })
}

fn repository(p: &Project) -> ir::Repository {
    ir::Repository {
        full_name: p.path_with_namespace.clone(),
        default_branch: p.default_branch.clone(),
        forge: "gitlab".into(),
        ..Default::default()
    }
}

fn actor(username: &str, id: i64) -> ir::Actor {
    ir::Actor {
        login: username.into(),
        id: if id > 0 {
            id.to_string()
        } else {
            String::new()
        },
        ..Default::default()
    }
}

fn convert_push(p: PushPayload) -> Result<Hook, WebhookError> {
    if is_zero_sha(&p.after) {
        return Ok(Hook::Ignore(format!("{} was deleted", p.git_ref)));
    }
    let actor = actor(&p.user_username, p.user_id);
    if let Some(tag) = p.git_ref.strip_prefix("refs/tags/") {
        let event = ir::Event {
            r#type: "tag".into(),
            r#ref: p.git_ref.clone(),
            sha: p.after.clone(),
            tag: tag.into(),
            repository: MessageField::some(repository(&p.project)),
            actor: MessageField::some(actor),
            ..Default::default()
        };
        return Ok(Hook::Run(Box::new(HookRun {
            event,
            repo: forge_repo(&p.project)?,
            diff: DiffBase::None,
            peel_tag: true,
        })));
    }
    let Some(branch) = p.git_ref.strip_prefix("refs/heads/") else {
        return Ok(Hook::Ignore(format!(
            "pushes to {} don't start runs",
            p.git_ref
        )));
    };
    let new_branch = p.before.is_empty() || is_zero_sha(&p.before);
    // GitLab lists the oldest commit first and sends at most the newest 20.
    let commit_messages = p.commits.iter().map(|c| c.message.clone()).collect();
    let event = ir::Event {
        r#type: "push".into(),
        r#ref: p.git_ref.clone(),
        sha: p.after.clone(),
        before_sha: if new_branch {
            String::new()
        } else {
            p.before.clone()
        },
        branch: branch.into(),
        commit_messages,
        repository: MessageField::some(repository(&p.project)),
        actor: MessageField::some(actor),
        ..Default::default()
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.project)?,
        diff: if new_branch {
            DiffBase::NewBranch
        } else {
            DiffBase::Before(p.before)
        },
        peel_tag: false,
    })))
}

fn convert_merge_request(p: MergeRequestPayload) -> Result<Hook, WebhookError> {
    let mr = &p.object_attributes;
    // Opened, reopened, or updated with new code (`oldrev`). Approvals,
    // edits, labels, closing and merging don't change the code.
    let code_changed = match mr.action.as_str() {
        "open" | "reopen" => true,
        "update" => mr.oldrev.as_deref().is_some_and(|r| !r.is_empty()),
        _ => false,
    };
    if !code_changed {
        let what = if mr.action == "update" {
            "an update without new commits".to_string()
        } else {
            format!("merge request action {:?}", mr.action)
        };
        return Ok(Hook::Ignore(format!("{what} doesn't start runs")));
    }
    let from_fork = mr.source_project_id != mr.target_project_id;
    if from_fork {
        return Ok(Hook::Ignore(
            "merge requests from forks don't run yet: they need approval, which Hod doesn't have"
                .into(),
        ));
    }
    let event = ir::Event {
        r#type: "pull_request".into(),
        r#ref: format!("refs/merge-requests/{}/head", mr.iid),
        sha: mr.last_commit.id.clone(),
        repository: MessageField::some(repository(&p.project)),
        actor: MessageField::some(actor(
            p.user.as_ref().map_or("", |u| &u.username),
            p.user.as_ref().map_or(0, |u| u.id),
        )),
        pull_request: MessageField::some(ir::PullRequest {
            number: mr.iid,
            title: mr.title.clone(),
            base_branch: mr.target_branch.clone(),
            head_branch: mr.source_branch.clone(),
            from_fork,
            draft: mr.draft,
            labels: p.labels.iter().map(|l| l.title.clone()).collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.project)?,
        // GitLab sends no base commit: compare with the target branch.
        diff: DiffBase::Branch(mr.target_branch.clone()),
        peel_tag: false,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gitlab() -> GitLab {
        GitLab::new(
            "https://gitlab.example.com/",
            "glpat-x",
            Some("token"),
            Some(&format!("whsec_{}", BASE64.encode([7u8; 32]))),
        )
        .unwrap()
    }

    fn signed(id: &str, ts: u64, body: &[u8], token: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert("webhook-id", id.parse().unwrap());
        h.insert("webhook-timestamp", ts.to_string().parse().unwrap());
        let sig = signature(&[7u8; 32], id, &ts.to_string(), body);
        h.insert(
            "webhook-signature",
            format!("v1,bm90LWl0 {sig}").parse().unwrap(),
        );
        h.insert("x-gitlab-token", token.parse().unwrap());
        h
    }

    fn now() -> u64 {
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    #[test]
    fn signed_webhooks_are_checked_with_their_id_and_time() {
        let g = gitlab();
        let body = br#"{"object_kind":"push"}"#;
        assert_eq!(
            g.verify(&signed("msg_1", now(), body, "token"), body),
            Ok(())
        );
        // Another body, another ID, a wrong secret token, an old timestamp.
        assert!(
            g.verify(&signed("msg_1", now(), body, "token"), b"{}")
                .is_err()
        );
        let mut h = signed("msg_1", now(), body, "token");
        h.insert("webhook-id", "msg_2".parse().unwrap());
        assert!(g.verify(&h, body).is_err());
        assert!(
            g.verify(&signed("msg_1", now(), body, "nope"), body)
                .is_err()
        );
        let old = now() - 10 * 60;
        let err = g
            .verify(&signed("msg_1", old, body, "token"), body)
            .unwrap_err();
        assert!(err.to_string().contains("5 minutes"), "{err}");
        // The right signature, cut short.
        let ts = now().to_string();
        let full = signature(&[7u8; 32], "msg_1", &ts, body);
        let bytes = BASE64.decode(full.strip_prefix("v1,").unwrap()).unwrap();
        let mut h = signed("msg_1", now(), body, "token");
        h.insert("webhook-timestamp", ts.parse().unwrap());
        let short = format!("v1,{}", BASE64.encode(&bytes[..16]));
        h.insert("webhook-signature", short.parse().unwrap());
        assert!(g.verify(&h, body).is_err());
        // Unsigned.
        let mut h = HeaderMap::new();
        h.insert("x-gitlab-token", "token".parse().unwrap());
        assert!(g.verify(&h, body).is_err());
    }

    #[test]
    fn a_timestamp_far_in_the_future_is_refused_without_a_panic() {
        let g = gitlab();
        let body = br#"{"object_kind":"push"}"#;
        for ts in [u64::MAX, u64::MAX / 2, now() + 10 * 60] {
            let err = g
                .verify(&signed("msg_1", ts, body, "token"), body)
                .unwrap_err();
            assert!(err.to_string().contains("5 minutes"), "{ts}: {err}");
        }
    }

    #[test]
    fn a_token_alone_is_enough_when_no_signing_token_is_set() {
        let g = GitLab::new("https://gitlab.example.com", "t", Some("s3cret"), None).unwrap();
        assert!(g.token_only());
        let mut h = HeaderMap::new();
        h.insert("x-gitlab-token", "s3cret".parse().unwrap());
        assert_eq!(g.verify(&h, b"{}"), Ok(()));
        h.insert("x-gitlab-token", "s3cre".parse().unwrap());
        assert!(g.verify(&h, b"{}").is_err());
    }

    #[test]
    fn configuration_needs_a_secret_and_a_well_formed_signing_token() {
        let new =
            |s: Option<&str>, k: Option<&str>| GitLab::new("https://g", "t", s, k).map(|_| ());
        assert!(new(None, None).is_err());
        assert!(new(Some(""), Some("")).is_err());
        assert!(new(None, Some("abc")).is_err());
        assert!(new(None, Some("whsec_!!")).is_err());
        assert!(new(None, Some(&format!("whsec_{}", BASE64.encode([1u8; 8])))).is_err());
        assert!(new(None, Some(&format!("whsec_{}", BASE64.encode([1u8; 32])))).is_ok());
    }

    #[test]
    fn event_names_and_delivery_ids() {
        let g = gitlab();
        let mut h = HeaderMap::new();
        h.insert("x-gitlab-event", "Merge Request Hook".parse().unwrap());
        h.insert("idempotency-key", "f5e5f430-f57b".parse().unwrap());
        assert_eq!(g.event_name(&h).unwrap(), "merge_request");
        assert_eq!(g.delivery_id(&h).unwrap(), "f5e5f430-f57b");
        h.insert("x-gitlab-event", "Tag Push Hook".parse().unwrap());
        h.insert("webhook-id", "msg_9".parse().unwrap());
        assert_eq!(g.event_name(&h).unwrap(), "tag_push");
        assert_eq!(g.delivery_id(&h).unwrap(), "msg_9");
    }

    #[test]
    fn repos_on_this_forge_may_be_in_nested_groups() {
        let g = gitlab();
        let r = g
            .repo_for_url("https://gitlab.example.com/group/sub/app.git")
            .unwrap();
        assert_eq!((r.owner.as_str(), r.name.as_str()), ("group/sub", "app"));
        assert_eq!(project_id(&r), "group%2Fsub%2Fapp");
        // As statuses store it, and the sender reads it back.
        assert_eq!(RepoRef::parse_nested(&r.to_string()), Some(r.clone()));
        assert!(
            g.repo_for_url("https://gitlab.example.com/app.git")
                .is_none()
        );
        assert!(
            g.repo_for_url("https://gitlab.example.com/a/../b.git")
                .is_none()
        );
        assert!(
            g.repo_for_url("https://other.example.com/a/b.git")
                .is_none()
        );
    }
}
