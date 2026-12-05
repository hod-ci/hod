//! `GET …/jobs/{job}/rows/stream`: one attempt's log rows as Server-Sent
//! Events (logs.md, section 5). The stream sends final rows past the
//! client's last one as `rows` events (`id`: the last row's number), the
//! live area as `live` events when it changes, then `end` once the attempt
//! has ended and every row was sent.
//!
//! Rows are read from the store; the log hub's live chunks only wake the
//! stream, since a batch's rows commit with its bytes. With no wake-up for
//! a second (the runner talks to another server), it looks anyway.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use hod_api::{
    Chain, LIVE_EVENT, LOG_END_EVENT, LogEnd, LogLive, LogRow, LogRowsEvent, ROWS_EVENT,
};
use tokio::sync::{broadcast, mpsc};

use crate::App;
use crate::rows::{LogRef, MAX_PAGE};
use crate::stream_gate::StreamEnd;

/// How long a stream waits for a wake-up before it reads the store.
const POLL: Duration = Duration::from_secs(1);
/// How often an idle stream sends a comment, so proxies keep it open.
const KEEP_ALIVE: Duration = Duration::from_secs(15);
/// Rows per `rows` event while catching up.
const PAGE: u64 = 1000;

/// The rows stream of `log` from the row after `after`; `plain` leaves out
/// spans and styles.
pub fn stream(
    app: Arc<App>,
    log: LogRef,
    after: u64,
    plain: bool,
    ended: StreamEnd,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let (tx, mut rx) = mpsc::channel(16);
    tokio::spawn(async move {
        let mut f = Follower {
            app: app.clone(),
            log,
            after,
            plain,
            styles: BTreeSet::new(),
            live: Vec::new(),
            tx,
            ended,
        };
        if let Err(e) = f.run().await {
            tracing::warn!(job = %f.log.job, attempt = f.log.attempt, error = %Chain(&*e), "streaming log rows");
        }
        app.logs
            .unsubscribe(f.log.job, f.log.attempt, f.log.service.as_deref());
    });
    let events = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx).map(|e| e.map(Ok)));
    Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
}

/// One viewer of one log's rows.
struct Follower {
    app: Arc<App>,
    log: LogRef,
    /// The last row sent.
    after: u64,
    plain: bool,
    /// Styles sent.
    styles: BTreeSet<u16>,
    /// The live area last sent.
    live: Vec<LogRow>,
    tx: mpsc::Sender<Event>,
    /// Cancelled when the stream must end ([`crate::stream_gate`]).
    ended: StreamEnd,
}

/// Why a stream stops early.
enum Stop {
    /// The viewer went away, or the stream ended (crate::stream_gate).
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
        // missed: it wakes the stream, or the next read has it.
        let mut wake = Some(self.app.logs.subscribe(
            self.log.job,
            self.log.attempt,
            self.log.service.as_deref(),
        ));
        loop {
            if self.catch_up().await? {
                return self.end().await;
            }
            let woke = match &mut wake {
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
            if let Some(Err(broadcast::error::RecvError::Closed)) = woke {
                // The attempt's logs were archived here.
                wake = None;
            }
        }
    }

    /// The styles `rows` use that weren't sent yet, now counted as sent;
    /// none for a plain stream, whose rows lose their spans.
    async fn styles_for(
        &mut self,
        rows: &mut [hod_api::LogRow],
    ) -> Result<BTreeMap<u16, hod_api::LogStyle>, Stop> {
        let styles = if self.plain {
            crate::rows::plain(rows);
            BTreeMap::new()
        } else {
            self.log.styles(&self.app, &[&*rows], &self.styles).await?
        };
        self.styles.extend(styles.keys());
        Ok(styles)
    }

    /// Sends final rows past the last one sent, then the live area if it
    /// changed. True once the log is complete and all of it was sent.
    async fn catch_up(&mut self) -> Result<bool, Stop> {
        let state = self.log.state(&self.app).await?;
        while self.after < state.total {
            let to = state.total.min(self.after + PAGE.min(MAX_PAGE));
            let mut rows = self.log.rows(&self.app, self.after + 1, to).await?;
            let Some(last) = rows.last().map(|r| r.n) else {
                break;
            };
            let styles = self.styles_for(&mut rows).await?;
            self.emit(
                Event::default()
                    .event(ROWS_EVENT)
                    .id(last.to_string())
                    .json_data(LogRowsEvent { rows, styles })?,
            )
            .await?;
            self.after = last;
        }
        if state.live != self.live {
            let mut rows = state.live.clone();
            let styles = self.styles_for(&mut rows).await?;
            self.emit(
                Event::default()
                    .event(LIVE_EVENT)
                    .json_data(LogLive { rows, styles })?,
            )
            .await?;
            self.live = state.live;
        }
        Ok(state.complete && self.after >= state.total)
    }

    async fn end(&mut self) -> Result<(), Stop> {
        let result = self
            .app
            .store
            .job_attempts(self.log.org, self.log.job)
            .await?
            .into_iter()
            .find(|a| a.attempt == self.log.attempt)
            .and_then(|a| a.result);
        self.emit(Event::default().event(LOG_END_EVENT).json_data(LogEnd {
            attempt: self.log.attempt,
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
