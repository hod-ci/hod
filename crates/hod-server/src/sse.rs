//! What every Server-Sent Events stream the API serves shares: how its
//! events reach the client, kept alive while idle, and how a follower
//! that feeds it sends and stops.

use std::convert::Infallible;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use hod_api::{LOG_END_EVENT, LogEnd};
use hod_store::OrgId;
use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::App;

/// How often an idle stream sends a comment, so proxies keep it open.
pub(crate) const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// Where a reconnecting client resumes: the `Last-Event-ID` it sends back
/// (the `id` of the last event it got), if that is a number.
pub(crate) fn last_event_id(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

/// A stream as a response. nginx buffers responses unless told not to,
/// and a buffered stream arrives in lumps, if at all.
pub(crate) fn response(sse: impl IntoResponse) -> Response {
    (
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        sse,
    )
        .into_response()
}

/// The events a follower sends on `rx`, as a stream that sends a comment
/// every [`KEEP_ALIVE`] while idle.
pub(crate) fn sse(
    mut rx: mpsc::Receiver<Event>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let events = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok)));
    Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

/// Why a stream stops early.
pub(crate) enum Stop {
    /// The viewer went away, or the stream ended ([`crate::stream_gate`]).
    Gone,
    Error(crate::Error),
}

impl<E: Into<crate::Error>> From<E> for Stop {
    fn from(e: E) -> Stop {
        Stop::Error(e.into())
    }
}

/// How a follower ended: a viewer gone, or a stream ended, is no error.
pub(crate) fn outcome(followed: Result<(), Stop>) -> Result<(), crate::Error> {
    match followed {
        Ok(()) | Err(Stop::Gone) => Ok(()),
        Err(Stop::Error(e)) => Err(e),
    }
}

/// Sends `event` on `tx`. Nothing more once the stream has ended
/// (`ended`), even with room to send it: the caller may no longer be
/// allowed to see it. A viewer too slow to take it doesn't hold a stopping
/// server up.
pub(crate) async fn emit(
    ended: &CancellationToken,
    tx: &mpsc::Sender<Event>,
    event: Event,
) -> Result<(), Stop> {
    tokio::select! {
        biased;
        () = ended.cancelled() => Err(Stop::Gone),
        sent = tx.send(event) => sent.map_err(|_| Stop::Gone),
    }
}

/// The next live item, or never once there is no channel: in a
/// `select!`, a follower without one waits on its other branches alone.
pub(crate) async fn recv_live<T: Clone>(
    rx: &mut Option<broadcast::Receiver<T>>,
) -> Result<T, broadcast::error::RecvError> {
    match rx {
        Some(rx) => rx.recv().await,
        None => std::future::pending().await,
    }
}

/// The `end` event of a log of `job`'s `attempt`: how the attempt ended.
pub(crate) async fn end_event(
    app: &App,
    org: OrgId,
    job: Uuid,
    attempt: i32,
) -> Result<Event, Stop> {
    let result = app
        .store
        .job_attempts(org, job)
        .await?
        .into_iter()
        .find(|a| a.attempt == attempt)
        .and_then(|a| a.result);
    Ok(Event::default()
        .event(LOG_END_EVENT)
        .json_data(LogEnd { attempt, result })?)
}

#[cfg(test)]
mod tests {
    use futures_util::StreamExt;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn an_idle_stream_sends_a_comment_every_keep_alive() {
        let (_tx, rx) = mpsc::channel(1);
        let mut body = sse(rx).into_response().into_body().into_data_stream();
        let early = KEEP_ALIVE - Duration::from_millis(10);
        assert!(tokio::time::timeout(early, body.next()).await.is_err());
        // A timeout, so a stream that never sends fails rather than hangs.
        let comment = tokio::time::timeout(Duration::from_millis(20), body.next());
        let comment = comment.await.unwrap().unwrap().unwrap();
        assert!(comment.starts_with(b":"), "{comment:?}");
        let again = tokio::time::timeout(KEEP_ALIVE + Duration::from_millis(10), body.next());
        assert!(again.await.unwrap().unwrap().unwrap().starts_with(b":"));
    }

    #[tokio::test(start_paused = true)]
    async fn without_a_live_channel_nothing_comes() {
        let mut none: Option<broadcast::Receiver<u8>> = None;
        let wait = tokio::time::timeout(Duration::from_secs(3600), recv_live(&mut none));
        assert!(wait.await.is_err());
        let (tx, rx) = broadcast::channel(1);
        let mut some = Some(rx);
        tx.send(7).unwrap();
        assert_eq!(recv_live(&mut some).await.unwrap(), 7);
    }
}
