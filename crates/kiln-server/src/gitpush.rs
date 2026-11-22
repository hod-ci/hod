//! Checks a push against its step's grant (ADR-0014) before the git proxy
//! forwards it. A `git-receive-pack` request starts with pkt-lines naming
//! each ref update (`<old> <new> <ref>`, capabilities after a NUL on the
//! first), then a flush packet, then the pack. Those lines are read and
//! checked; then the whole request, unchanged, goes to the forge.
//!
//! Refused: refs the grant's patterns don't cover, deletions, push
//! certificates, and compressed requests (git doesn't compress pushes).

use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use bytes::{Bytes, BytesMut};
use futures_util::{Stream, StreamExt, stream};

/// The most the command list may take: it is a few lines per ref.
const MAX_COMMANDS: usize = 1 << 20;
const ZERO_SHA: &str = "0000000000000000000000000000000000000000";

/// What a push's command list asks for.
#[derive(Debug, PartialEq, Eq)]
struct Update {
    new: String,
    name: String,
}

/// Reads the command list at the start of `body`, checks it against
/// `patterns`, and returns the whole request to forward, with the refs and
/// commits it updates.
pub(crate) async fn check_commands<S>(
    body: S,
    headers: &HeaderMap,
    patterns: &[String],
) -> Result<(reqwest::Body, Vec<(String, String)>), Box<Response>>
where
    S: Stream<Item = Result<Bytes, std::io::Error>> + Send + Unpin + 'static,
{
    if headers
        .get(header::CONTENT_ENCODING)
        .is_some_and(|v| v != "identity")
    {
        return Err(refuse("compressed pushes aren't accepted".into()));
    }
    let mut body = body;
    let mut head = BytesMut::new();
    let updates = loop {
        match parse(&head) {
            Ok(Some(u)) => break u,
            Ok(None) => {}
            Err(e) => return Err(refuse(e)),
        }
        if head.len() > MAX_COMMANDS {
            return Err(refuse("the push's command list is too long".into()));
        }
        match body.next().await {
            Some(Ok(chunk)) => head.extend_from_slice(&chunk),
            Some(Err(e)) => return Err(refuse(format!("reading the push: {e}"))),
            None => return Err(refuse("the push ended before its command list did".into())),
        }
    };
    for u in &updates {
        if u.new == ZERO_SHA {
            return Err(refuse(format!(
                "{}: a push grant can't delete refs",
                u.name
            )));
        }
        if !kiln_pipeline::push::allowed(patterns, &u.name) {
            return Err(refuse(format!(
                "{}: this step may push only to {}",
                u.name,
                patterns.join(", ")
            )));
        }
    }
    let pushed = updates.into_iter().map(|u| (u.name, u.new)).collect();
    let head = stream::once(async move { Ok::<_, std::io::Error>(head.freeze()) });
    Ok((reqwest::Body::wrap_stream(head.chain(body)), pushed))
}

fn refuse(why: String) -> Box<Response> {
    tracing::info!(%why, "git proxy: push refused");
    Box::new(axum::response::IntoResponse::into_response((
        StatusCode::FORBIDDEN,
        format!("kiln: push refused: {why}\n"),
    )))
}

/// The ref updates in `buf`, once its command list is complete (`None`
/// until then).
fn parse(buf: &[u8]) -> Result<Option<Vec<Update>>, String> {
    let mut updates = Vec::new();
    let mut at = 0;
    loop {
        let Some(len) = buf.get(at..at + 4) else {
            return Ok(None);
        };
        let len = std::str::from_utf8(len)
            .ok()
            .and_then(|l| usize::from_str_radix(l, 16).ok())
            .ok_or("not a git push")?;
        if len == 0 {
            if updates.is_empty() {
                return Err("the push names no refs".into());
            }
            return Ok(Some(updates));
        }
        if len < 4 {
            return Err("not a git push".into());
        }
        let Some(line) = buf.get(at + 4..at + len) else {
            return Ok(None);
        };
        at += len;
        let line = std::str::from_utf8(line).map_err(|_| "not a git push")?;
        let line = line.split('\0').next().unwrap_or("").trim_end_matches('\n');
        if line.starts_with("shallow ") {
            continue;
        }
        if line.starts_with("push-cert") {
            return Err("push certificates aren't accepted".into());
        }
        let mut parts = line.split(' ');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(old), Some(new), Some(name), None)
                if old.len() == 40 && new.len() == 40 && name.starts_with("refs/") =>
            {
                updates.push(Update {
                    new: new.to_string(),
                    name: name.to_string(),
                });
            }
            _ => return Err(format!("not a ref update: {line:?}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(s: &str) -> String {
        format!("{:04x}{s}", s.len() + 4)
    }

    const A: &str = "1111111111111111111111111111111111111111";
    const B: &str = "2222222222222222222222222222222222222222";

    #[test]
    fn command_lists_are_parsed() {
        let first = pkt(&format!(
            "{ZERO_SHA} {A} refs/tags/v1\0report-status side-band-64k\n"
        ));
        let second = pkt(&format!("{A} {B} refs/heads/main\n"));
        let full = format!("{first}{second}0000PACK...");
        let got = parse(full.as_bytes()).unwrap().unwrap();
        assert_eq!(
            got,
            [
                Update {
                    new: A.into(),
                    name: "refs/tags/v1".into()
                },
                Update {
                    new: B.into(),
                    name: "refs/heads/main".into()
                },
            ]
        );
        // Not complete yet: wait for more.
        assert_eq!(parse(first.as_bytes()).unwrap(), None);
        assert_eq!(parse(&full.as_bytes()[..3]).unwrap(), None);
        assert!(parse(b"0000").is_err());
        assert!(parse(b"zzzz").is_err());
        assert!(parse(pkt("push-cert\0x\n").as_bytes()).is_err());
    }

    #[tokio::test]
    async fn only_granted_refs_go_through() {
        let body = |name: &str, new: &str| {
            let s = format!(
                "{}0000PACK",
                pkt(&format!("{A} {new} {name}\0report-status\n"))
            );
            stream::iter(vec![Ok::<_, std::io::Error>(Bytes::from(s))])
        };
        let grant = ["refs/tags/v*".to_string()];
        let h = HeaderMap::new();
        assert!(
            check_commands(body("refs/tags/v1", B), &h, &grant)
                .await
                .is_ok()
        );
        type Checked = Result<(reqwest::Body, Vec<(String, String)>), Box<Response>>;
        let no = |r: Checked| r.err().map(|r| r.status());
        assert_eq!(
            no(check_commands(body("refs/heads/main", B), &h, &grant).await),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            no(check_commands(body("refs/tags/v1", ZERO_SHA), &h, &grant).await),
            Some(StatusCode::FORBIDDEN)
        );
        let mut gz = HeaderMap::new();
        gz.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        assert_eq!(
            no(check_commands(body("refs/tags/v1", B), &gz, &grant).await),
            Some(StatusCode::FORBIDDEN)
        );
    }
}
