//! Forgejo (and Gitea, which sends the same payloads): webhooks signed with
//! an HMAC-SHA256 of the body, and the commit status API. Payload shapes are
//! Forgejo's `modules/structs/hook.go` and `pull.go`.

use hod_api::Chain;
use std::sync::atomic::{AtomicBool, Ordering};

use buffa::MessageField;
use hmac::Mac as _;
use hod_proto::hod::v1 as ir;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;

use crate::{
    BoxFuture, CommitStatus, DiffBase, Forge, ForgeInfo, ForgeRepo, ForgeSetup, HeaderMap, Hook,
    HookRun, RepoRef, StatusError, StatusState, WebhookError, checked_delivery_id, header,
    hmac_sha256, is_zero_sha, retryable, short_sha, truncate,
};

/// The longest commit status description Hod sends.
const MAX_DESCRIPTION: usize = 140;

/// A Forgejo instance: its URL, an API token for commit statuses, and the
/// webhook secret.
pub struct Forgejo {
    url: String,
    token: SecretString,
    secret: SecretString,
    http: reqwest::Client,
    /// Forgejo 16 and later accept the `skipped` state; before that, skipped
    /// jobs are reported as `success`. Set by [`Forge::probe`].
    skipped: AtomicBool,
}

impl Forgejo {
    /// A Forgejo at `url` (such as `https://codeberg.org`).
    pub fn new(url: &str, token: &str, secret: &str) -> Forgejo {
        Forgejo {
            url: url.trim_end_matches('/').to_string(),
            token: token.into(),
            secret: secret.into(),
            http: crate::http_client(),
            skipped: AtomicBool::new(true),
        }
    }

    /// The forge's URL, without a trailing slash.
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// The signature of `body`, as Forgejo sends it in `X-Forgejo-Signature`:
/// the lowercase hex HMAC-SHA256 of the raw body, keyed by the secret.
pub fn signature(secret: &str, body: &[u8]) -> String {
    let mac = hmac_sha256(secret.as_bytes(), &[body]);
    hex::encode(mac.finalize().into_bytes())
}

impl Forge for Forgejo {
    fn kind(&self) -> &'static str {
        "forgejo"
    }

    fn verify(&self, headers: &HeaderMap, body: &[u8]) -> Result<(), WebhookError> {
        // Gitea sends the same signature under its own name.
        let Some(got) =
            header(headers, "x-forgejo-signature").or_else(|| header(headers, "x-gitea-signature"))
        else {
            return Err(WebhookError::Signature(
                "no X-Forgejo-Signature: set the webhook's secret".into(),
            ));
        };
        let Ok(got) = hex::decode(got) else {
            return Err(WebhookError::Signature("malformed signature".into()));
        };
        let mac = hmac_sha256(self.secret.expose_secret().as_bytes(), &[body]);
        if mac.verify_slice(&got).is_ok() {
            Ok(())
        } else {
            Err(WebhookError::Signature(
                "the signature doesn't match: is the webhook's secret Hod's?".into(),
            ))
        }
    }

    fn delivery_id(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        let id = header(headers, "x-forgejo-delivery")
            .or_else(|| header(headers, "x-gitea-delivery"))
            .ok_or_else(|| WebhookError::Invalid("no X-Forgejo-Delivery header".into()))?;
        checked_delivery_id(id, "X-Forgejo-Delivery")
    }

    fn event_name(&self, headers: &HeaderMap) -> Result<String, WebhookError> {
        // X-Forgejo-Event is the group (`pull_request` for every pull request
        // action); X-Forgejo-Event-Type is finer (`pull_request_sync`). The
        // payload's `action` says the rest.
        header(headers, "x-forgejo-event")
            .or_else(|| header(headers, "x-gitea-event"))
            .map(str::to_string)
            .ok_or_else(|| WebhookError::Invalid("no X-Forgejo-Event header".into()))
    }

    fn parse(&self, event: &str, body: &[u8]) -> Result<Hook, WebhookError> {
        let invalid = |e: serde_json::Error| WebhookError::Invalid(format!("{event} payload: {e}"));
        match event {
            "push" => convert_push(serde_json::from_slice(body).map_err(invalid)?),
            "pull_request" => convert_pull_request(serde_json::from_slice(body).map_err(invalid)?),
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
        let auth = crate::GitAuth {
            url: self.url.clone(),
            authorization: format!("token {}", self.token.expose_secret()),
        };
        Box::pin(async move { Ok(Some(auth)) })
    }

    fn repo_for_url(&self, url: &str) -> Option<RepoRef> {
        RepoRef::parse(crate::repo_path(&self.url, url)?)
    }

    fn repository<'a>(
        &'a self,
        name: &'a RepoRef,
        id: Option<i64>,
    ) -> BoxFuture<'a, Result<Option<ForgeRepo>, StatusError>> {
        Box::pin(async move {
            let path = match id {
                Some(id) => format!("repositories/{id}"),
                None => format!("repos/{}/{}", name.owner, name.name),
            };
            let r = self
                .http
                .get(format!("{}/api/v1/{path}", self.url))
                .header(
                    "authorization",
                    format!("token {}", self.token.expose_secret()),
                )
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
                message: format!("Forgejo's answer isn't a repository: {e}"),
            };
            let found: Repository = r.json().await.map_err(|e| bad(&e))?;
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
            let mut state = status.state;
            let mut description = status.description.clone();
            // Forgejo has no such states.
            if matches!(state, StatusState::Cancelled | StatusState::TimedOut) {
                state = StatusState::Failure;
            }
            if state == StatusState::Skipped && !self.skipped.load(Ordering::Relaxed) {
                state = StatusState::Success;
                if description.is_empty() {
                    description = "skipped".into();
                }
            }
            let description = truncate(&description, MAX_DESCRIPTION);
            let mut body = serde_json::json!({
                "context": status.context,
                "state": state.as_str(),
                "description": description,
            });
            if !status.target_url.is_empty() {
                body["target_url"] = status.target_url.clone().into();
            }
            let url = format!(
                "{}/api/v1/repos/{}/{}/statuses/{sha}",
                self.url, repo.owner, repo.name
            );
            let r = self
                .http
                .post(&url)
                .header(
                    "authorization",
                    format!("token {}", self.token.expose_secret()),
                )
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
            Err(StatusError {
                retryable: retryable(code),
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
        let setup = ForgeSetup::Webhook {
            url: self.url.clone(),
            events: vec!["push", "pull_request"],
            auth: Vec::new(),
        };
        Box::pin(async move { Ok(setup) })
    }

    fn probe(&self) -> BoxFuture<'_, Result<ForgeInfo, StatusError>> {
        Box::pin(async move {
            let get = |path: &str| {
                self.http
                    .get(format!("{}/api/v1/{path}", self.url))
                    .header(
                        "authorization",
                        format!("token {}", self.token.expose_secret()),
                    )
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
                login: String,
            }
            let v: Version = get("version")
                .await
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?
                .error_for_status()
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?
                .json()
                .await
                .map_err(|e| err(false, format!("{}/api/v1/version: {}", self.url, Chain(&e))))?;
            let me = get("user")
                .await
                .map_err(|e| err(true, format!("{}: {}", self.url, Chain(&e))))?;
            if !me.status().is_success() {
                return Err(err(
                    true,
                    format!(
                        "{} refused Hod's token ({}): check HOD_FORGEJO_TOKEN",
                        self.url,
                        me.status()
                    ),
                ));
            }
            let me: Me = me
                .json()
                .await
                .map_err(|e| err(false, format!("{}/api/v1/user: {}", self.url, Chain(&e))))?;
            self.skipped
                .store(major(&v.version).is_none_or(|m| m >= 16), Ordering::Relaxed);
            Ok(ForgeInfo {
                version: v.version,
                user: me.login,
            })
        })
    }
}

/// The major version of `17.0.1+gitea-1.22.0`.
fn major(version: &str) -> Option<u32> {
    version.split(['.', '+', '-']).next()?.parse().ok()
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
    repository: Repository,
    pusher: Option<User>,
    sender: Option<User>,
}

#[derive(Deserialize)]
struct PayloadCommit {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Repository {
    id: i64,
    full_name: String,
    #[serde(default)]
    default_branch: String,
    clone_url: String,
}

#[derive(Deserialize)]
struct User {
    #[serde(default)]
    login: String,
    #[serde(default)]
    id: u64,
}

#[derive(Deserialize)]
struct PullRequestPayload {
    action: String,
    pull_request: PullRequest,
    repository: Repository,
    sender: Option<User>,
}

#[derive(Deserialize)]
struct PullRequest {
    number: i64,
    #[serde(default)]
    title: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    labels: Vec<Label>,
    base: Branch,
    head: Branch,
    #[serde(default)]
    merge_base: String,
}

#[derive(Deserialize)]
struct Label {
    name: String,
}

#[derive(Deserialize)]
struct Branch {
    #[serde(rename = "ref")]
    git_ref: String,
    sha: String,
    repo_id: i64,
}

fn forge_repo(r: &Repository) -> Result<ForgeRepo, WebhookError> {
    let name = RepoRef::parse(&r.full_name).ok_or_else(|| {
        WebhookError::Invalid(format!(
            "repository name {:?} isn't owner/name",
            r.full_name
        ))
    })?;
    Ok(ForgeRepo {
        id: r.id,
        name,
        clone_url: r.clone_url.clone(),
        default_branch: r.default_branch.clone(),
    })
}

fn repository(r: &Repository) -> ir::Repository {
    ir::Repository {
        full_name: r.full_name.clone(),
        default_branch: r.default_branch.clone(),
        forge: "forgejo".into(),
        ..Default::default()
    }
}

fn actor(login: Option<&User>) -> ir::Actor {
    ir::Actor {
        login: login.map(|u| u.login.clone()).unwrap_or_default(),
        id: login
            .map(|u| u.id)
            .filter(|id| *id > 0)
            .map(|id| id.to_string())
            .unwrap_or_default(),
        ..Default::default()
    }
}

fn convert_push(p: PushPayload) -> Result<Hook, WebhookError> {
    if is_zero_sha(&p.after) {
        return Ok(Hook::Ignore(format!("{} was deleted", p.git_ref)));
    }
    let actor = actor(p.pusher.as_ref().or(p.sender.as_ref()));
    if let Some(tag) = p.git_ref.strip_prefix("refs/tags/") {
        let event = ir::Event {
            r#type: "tag".into(),
            r#ref: p.git_ref.clone(),
            sha: p.after.clone(),
            tag: tag.into(),
            repository: MessageField::some(repository(&p.repository)),
            actor: MessageField::some(actor.clone()),
            ..Default::default()
        };
        return Ok(Hook::Run(Box::new(HookRun {
            event,
            repo: forge_repo(&p.repository)?,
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
    // Forgejo lists the newest commit first and caps the list
    // ([webhook] PAYLOAD_COMMIT_LIMIT, 15 by default).
    let commit_messages = p.commits.iter().rev().map(|c| c.message.clone()).collect();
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
        repository: MessageField::some(repository(&p.repository)),
        actor: MessageField::some(actor),
        ..Default::default()
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.repository)?,
        diff: if new_branch {
            DiffBase::NewBranch
        } else {
            DiffBase::Before(p.before)
        },
        peel_tag: false,
    })))
}

fn convert_pull_request(p: PullRequestPayload) -> Result<Hook, WebhookError> {
    // Opened, new commits, reopened. Edits, labels, reviews and closing don't
    // change the code.
    if !matches!(p.action.as_str(), "opened" | "synchronized" | "reopened") {
        return Ok(Hook::Ignore(format!(
            "pull request action {:?} doesn't start runs",
            p.action
        )));
    }
    let pr = &p.pull_request;
    let from_fork = pr.head.repo_id != pr.base.repo_id;
    if from_fork {
        return Ok(Hook::Ignore(
            "pull requests from forks don't run yet: they need approval, which Hod doesn't have"
                .into(),
        ));
    }
    let event = ir::Event {
        r#type: "pull_request".into(),
        r#ref: format!("refs/pull/{}/head", pr.number),
        sha: pr.head.sha.clone(),
        repository: MessageField::some(repository(&p.repository)),
        actor: MessageField::some(actor(p.sender.as_ref())),
        pull_request: MessageField::some(ir::PullRequest {
            number: pr.number,
            title: pr.title.clone(),
            base_branch: pr.base.git_ref.clone(),
            head_branch: pr.head.git_ref.clone(),
            from_fork,
            draft: pr.draft,
            labels: pr.labels.iter().map(|l| l.name.clone()).collect(),
            ..Default::default()
        }),
        ..Default::default()
    };
    let diff = if pr.merge_base.is_empty() {
        DiffBase::Before(pr.base.sha.clone())
    } else {
        DiffBase::MergeBase(pr.merge_base.clone())
    };
    Ok(Hook::Run(Box::new(HookRun {
        event,
        repo: forge_repo(&p.repository)?,
        diff,
        peel_tag: false,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(major("17.0.1+gitea-1.22.0"), Some(17));
        assert_eq!(major("1.21.11-1"), Some(1));
        assert_eq!(major("dev"), None);
    }

    #[test]
    fn repos_on_this_forge() {
        let f = Forgejo::new("http://localhost:3000/", "t", "s");
        let r = f.repo_for_url("http://localhost:3000/hod/hod.git").unwrap();
        assert_eq!(r.to_string(), "hod/hod");
        assert!(f.repo_for_url("http://localhost:3000/hod/hod").is_some());
        assert!(
            f.repo_for_url("http://localhost:30000/hod/hod.git")
                .is_none()
        );
        assert!(f.repo_for_url("http://other/hod/hod.git").is_none());
        assert!(f.repo_for_url("http://localhost:3000/a/b/c.git").is_none());
        assert!(f.repo_for_url("http://localhost:3000/../x.git").is_none());
        // Other URLs of the same repository: another case, an ssh remote, a
        // trailing slash. The path keeps the URL's case.
        for url in [
            "http://LocalHost:3000/Hod/Hod/",
            "git@localhost:Hod/Hod.git",
            "ssh://git@localhost:2222/Hod/Hod.git",
        ] {
            assert_eq!(
                f.repo_for_url(url).map(|r| r.to_string()).as_deref(),
                Some("Hod/Hod"),
                "{url}"
            );
        }
    }
}
