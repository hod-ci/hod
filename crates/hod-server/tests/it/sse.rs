//! Reading Server-Sent Events in tests.

use std::time::Duration;

/// One Server-Sent Event: its name, id and data.
#[derive(Debug, PartialEq)]
pub(crate) struct SseEvent {
    pub(crate) event: String,
    pub(crate) id: Option<String>,
    pub(crate) data: serde_json::Value,
}

/// A stream of Server-Sent Events, read event by event.
pub(crate) struct SseStream {
    resp: reqwest::Response,
    buf: Vec<u8>,
}

impl SseStream {
    /// Sends `req`, which must open a stream.
    pub(crate) async fn open(req: reqwest::RequestBuilder) -> SseStream {
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.headers()["content-type"], "text/event-stream");
        assert_eq!(resp.headers()["x-accel-buffering"], "no");
        SseStream {
            resp,
            buf: Vec::new(),
        }
    }

    /// The next event, skipping comments; `None` once the stream closes.
    /// Fails after 10 s without one.
    pub(crate) async fn next(&mut self) -> Option<SseEvent> {
        self.next_within(Duration::from_secs(10))
            .await
            .expect("no event within 10 s")
    }

    /// The next event within `wait`: `Err` if none came, `Ok(None)` once
    /// the stream closes.
    pub(crate) async fn next_within(&mut self, wait: Duration) -> Result<Option<SseEvent>, ()> {
        let read = async {
            loop {
                if let Some(at) = self.buf.windows(2).position(|w| w == b"\n\n") {
                    let block: Vec<u8> = self.buf.drain(..at + 2).collect();
                    let block = String::from_utf8(block).unwrap();
                    let (mut event, mut id, mut data) = (String::new(), None, String::new());
                    for line in block.lines() {
                        if let Some(v) = line.strip_prefix("event: ") {
                            event = v.into();
                        } else if let Some(v) = line.strip_prefix("id: ") {
                            id = Some(v.into());
                        } else if let Some(v) = line.strip_prefix("data: ") {
                            data.push_str(v);
                        }
                    }
                    if event.is_empty() {
                        continue; // a comment
                    }
                    return Some(SseEvent {
                        event,
                        id,
                        data: serde_json::from_str(&data).unwrap(),
                    });
                }
                match self.resp.chunk().await {
                    Ok(Some(c)) => self.buf.extend_from_slice(&c),
                    Ok(None) | Err(_) => return None,
                }
            }
        };
        tokio::time::timeout(wait, read).await.map_err(drop)
    }
}
