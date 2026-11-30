//! `GET …/jobs/{job}/log/stream`: one attempt's log as Server-Sent Events
//! (rest-api.md, section 5). The stream sends what is stored from the
//! client's offset, then live chunks this server receives, then an `end`
//! event once the attempt has ended and everything before it was sent.
//!
//! Live chunks come from the log hub (logs.rs). A viewer that falls behind,
//! misses a chunk, or follows a job whose runner talks to another server
//! reads the database instead; with no live chunk for a second, it looks
//! there anyway.

use kiln_api::Chain;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use kiln_api::{JobStatus, LOG_END_EVENT, LOG_EVENT, LogEnd, LogText};
use kiln_store::OrgId;
use tokio::sync::{broadcast, mpsc};
use uuid::Uuid;

use crate::App;
use crate::stream_gate::StreamEnd;

/// How long a stream waits for a live chunk before it reads the database.
const POLL: Duration = Duration::from_secs(1);
/// How often an idle stream sends a comment, so proxies keep it open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// The stream of `job`'s `attempt`'s log from `offset`, or of its
/// `service`'s.
pub fn stream(
    app: Arc<App>,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    service: Option<String>,
    offset: u64,
    ended: StreamEnd,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, mut rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut f = Follower {
            app: app.clone(),
            org,
            job,
            attempt,
            service,
            offset,
            text: Utf8::default(),
            tx,
            ended,
        };
        if let Err(e) = f.run().await {
            tracing::warn!(%job, attempt, error = %Chain(&*e), "streaming a log");
        }
        app.logs.unsubscribe(job, attempt, f.service.as_deref());
    });
    let events = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok)));
    Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

/// One viewer of one attempt's log.
struct Follower {
    app: Arc<App>,
    org: OrgId,
    job: Uuid,
    attempt: i32,
    /// The service whose log it is; `None` for the job's.
    service: Option<String>,
    /// Bytes of the log read so far, including any held back in `text`.
    offset: u64,
    text: Utf8,
    tx: mpsc::Sender<Event>,
    /// Cancelled when the stream must end ([`crate::stream_gate`]).
    ended: StreamEnd,
}

/// Why a stream stops early.
enum Stop {
    /// The viewer went away.
    Gone,
    Error(crate::Error),
}

impl<E: Into<crate::Error>> From<E> for Stop {
    fn from(e: E) -> Stop {
        Stop::Error(e.into())
    }
}

impl Follower {
    async fn run(&mut self) -> Result<(), crate::Error> {
        match self.follow().await {
            Ok(()) | Err(Stop::Gone) => Ok(()),
            Err(Stop::Error(e)) => Err(e),
        }
    }

    async fn follow(&mut self) -> Result<(), Stop> {
        // Subscribe first, so nothing stored after the first read is
        // missed: it comes live, or the next read has it.
        let mut live = Some(self.app.logs.subscribe(
            self.job,
            self.attempt,
            self.service.as_deref(),
        ));
        loop {
            if self.catch_up().await? {
                return self.end().await;
            }
            // Live chunks while they continue where the stream is.
            loop {
                let next = match &mut live {
                    // An ended stream (the server stopping, or access
                    // changed) stops; the viewer reconnects from its last
                    // event, to another server or to this one once it is
                    // back, and is checked again.
                    Some(rx) => tokio::select! {
                        r = rx.recv() => Some(r),
                        () = tokio::time::sleep(POLL) => None,
                        () = self.tx.closed() => return Err(Stop::Gone),
                        () = self.ended.cancelled() => return Err(Stop::Gone),
                    },
                    None => tokio::select! {
                        () = tokio::time::sleep(POLL) => None,
                        () = self.tx.closed() => return Err(Stop::Gone),
                        () = self.ended.cancelled() => return Err(Stop::Gone),
                    },
                };
                match next {
                    Some(Ok(chunk)) => {
                        let end = chunk.offset + chunk.data.len() as u64;
                        if end <= self.offset {
                            continue;
                        }
                        if chunk.offset > self.offset {
                            break; // Missed some: read the database.
                        }
                        let skip =
                            usize::try_from(self.offset - chunk.offset).unwrap_or(usize::MAX);
                        self.send(chunk.data.get(skip..).unwrap_or_default())
                            .await?;
                    }
                    Some(Err(broadcast::error::RecvError::Lagged(_))) => break,
                    Some(Err(broadcast::error::RecvError::Closed)) => {
                        // The attempt's log was archived here.
                        live = None;
                        break;
                    }
                    None => break,
                }
            }
        }
    }

    /// Sends what the database has past the stream's offset. True once
    /// the attempt has ended and all of it was sent.
    async fn catch_up(&mut self) -> Result<bool, Stop> {
        let app = &self.app;
        let ended_unassigned = || async {
            // Never assigned (yet): it ends with the job, or when another
            // attempt replaces it.
            let job = app.store.job_lease(self.org, self.job).await?;
            Ok::<_, Stop>(
                job.is_none_or(|j| j.status == JobStatus::Ended || j.attempt > self.attempt),
            )
        };
        let (data, complete) = match app
            .store
            .log_state(self.org, self.job, self.attempt)
            .await?
        {
            None => (Vec::new(), ended_unassigned().await?),
            Some(_) => {
                crate::api::read_log(
                    app,
                    self.org,
                    self.job,
                    self.attempt,
                    self.service.as_deref(),
                    self.offset,
                    false,
                )
                .await?
            }
        };
        if !data.is_empty() {
            self.send(&data).await?;
        }
        Ok(complete)
    }

    /// Sends log bytes that start at the stream's offset.
    async fn send(&mut self, data: &[u8]) -> Result<(), Stop> {
        let start = self.offset - self.text.held();
        self.offset += data.len() as u64;
        let text = self.text.decode(data);
        if text.is_empty() {
            return Ok(());
        }
        let id = self.offset - self.text.held();
        self.emit(
            Event::default()
                .event(LOG_EVENT)
                .id(id.to_string())
                .json_data(LogText {
                    offset: start,
                    text,
                })?,
        )
        .await
    }

    /// Sends what is held back, then the `end` event.
    async fn end(&mut self) -> Result<(), Stop> {
        let rest = self.text.finish();
        if !rest.is_empty() {
            let start = self.offset - rest.len() as u64;
            let text = String::from_utf8_lossy(&rest).into_owned();
            self.emit(
                Event::default()
                    .event(LOG_EVENT)
                    .id(self.offset.to_string())
                    .json_data(LogText {
                        offset: start,
                        text,
                    })?,
            )
            .await?;
        }
        let result = self
            .app
            .store
            .job_attempts(self.org, self.job)
            .await?
            .into_iter()
            .find(|a| a.attempt == self.attempt)
            .and_then(|a| a.result);
        self.emit(Event::default().event(LOG_END_EVENT).json_data(LogEnd {
            attempt: self.attempt,
            result,
        })?)
        .await
    }

    async fn emit(&self, event: Event) -> Result<(), Stop> {
        // Nothing more once the stream has ended, even with room to send
        // it: the caller may no longer be allowed to see it. A viewer too
        // slow to take it doesn't hold a stopping server up.
        tokio::select! {
            biased;
            () = self.ended.cancelled() => Err(Stop::Gone),
            sent = self.tx.send(event) => sent.map_err(|_| Stop::Gone),
        }
    }
}

/// UTF-8 decoding across chunk boundaries: a character cut by a boundary
/// waits for the rest; invalid bytes become U+FFFD.
#[derive(Default)]
struct Utf8 {
    held: Vec<u8>,
}

impl Utf8 {
    /// Bytes held back, waiting for the rest of a character.
    fn held(&self) -> u64 {
        self.held.len() as u64
    }

    /// The text of the held bytes and `data`, holding back an incomplete
    /// character at the end.
    fn decode(&mut self, data: &[u8]) -> String {
        let mut buf = std::mem::take(&mut self.held);
        buf.extend_from_slice(data);
        let mut out = String::with_capacity(buf.len());
        let mut rest = buf.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    out.push_str(s);
                    return out;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    out.push_str(std::str::from_utf8(good).unwrap_or_default());
                    match e.error_len() {
                        Some(n) => {
                            out.push(char::REPLACEMENT_CHARACTER);
                            rest = &bad[n..];
                        }
                        None => {
                            self.held = bad.to_vec();
                            return out;
                        }
                    }
                }
            }
        }
    }

    /// The bytes still held at the end of the log.
    fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn characters_cut_by_chunks_wait_for_the_rest() {
        let mut u = Utf8::default();
        let s = "é→x".as_bytes(); // 2 + 3 + 1 bytes
        assert_eq!(u.decode(&s[..1]), "");
        assert_eq!(u.held(), 1);
        assert_eq!(u.decode(&s[1..3]), "é");
        assert_eq!(u.held(), 1);
        assert_eq!(u.decode(&s[3..]), "→x");
        assert_eq!(u.held(), 0);
        // Invalid bytes are replaced, the rest kept; \r is just a byte.
        assert_eq!(u.decode(b"a\xffb\r\n"), "a\u{fffd}b\r\n");
        assert_eq!(u.decode(&s[..1]), "");
        assert_eq!(u.finish(), &s[..1]);
    }
}
