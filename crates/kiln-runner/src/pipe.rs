//! The pipe between the runner supervisor and a job's process
//! (`kiln.runner.internal.v1`, ADR-0010): each message is a 4-byte big-endian length
//! followed by the encoded protobuf message.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, mpsc};

use buffa::Message;
use kiln_engine::{StorageError, StorageErrorKind};
use kiln_runner_proto::kiln::runner::internal::v1 as pipe;
use pipe::__buffa::oneof::{job_message, storage_reply, supervisor_message};
use zeroize::Zeroize;

/// Messages larger than this are refused, so a corrupt length can't make us
/// allocate gigabytes.
const MAX_MESSAGE: usize = 64 << 20;

/// A message framed for the pipe: its length, then the message.
pub(crate) fn encode_frame(m: &impl Message) -> io::Result<Vec<u8>> {
    let mut bytes = m.encode_to_vec();
    let len = u32::try_from(bytes.len()).map_err(|_| io::Error::other("message too large"))?;
    let mut frame = Vec::with_capacity(4 + bytes.len());
    frame.extend_from_slice(&len.to_be_bytes());
    frame.extend_from_slice(&bytes);
    // JobStart carries secret values: no copy is left in freed memory.
    bytes.zeroize();
    Ok(frame)
}

/// The length of the message a frame's 4-byte prefix announces, if it isn't
/// too large.
pub(crate) fn check_len(prefix: [u8; 4]) -> io::Result<usize> {
    let len = u32::from_be_bytes(prefix) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::other(format!(
            "message of {len} bytes is too large"
        )));
    }
    Ok(len)
}

/// Writes one framed message.
pub(crate) fn write_frame(w: &mut impl Write, m: &impl Message) -> io::Result<()> {
    w.write_all(&encode_frame(m)?)?;
    w.flush()
}

/// Reads one framed message, or `None` at the end of the stream.
pub(crate) fn read_frame<M: Message>(r: &mut impl Read) -> io::Result<Option<M>> {
    let mut len = [0u8; 4];
    match r.read_exact(&mut len) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let mut buf = vec![0u8; check_len(len)?];
    r.read_exact(&mut buf)?;
    let m = M::decode_from_slice(&buf);
    // JobStart carries secret values.
    buf.zeroize();
    m.map(Some)
        .map_err(|e| io::Error::other(format!("bad message: {e}")))
}

/// What a storage request got back, unless it failed.
#[derive(Debug, PartialEq)]
pub(crate) enum Reply {
    /// A directory with what was asked for, and whether it is for the key
    /// asked for (only a dependency cache's may not be).
    Found(PathBuf, bool),
    /// Nothing is stored under that name.
    NotFound,
    /// Stored.
    Stored,
    /// A step's OIDC token, and when it expires in milliseconds since the
    /// Unix epoch.
    Identity(TokenValue, i64),
}

/// An OIDC token's value: its `Debug` shows none of it.
#[derive(PartialEq)]
pub(crate) struct TokenValue(pub(crate) String);

impl std::fmt::Debug for TokenValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TokenValue(..)")
    }
}

/// A storage request's reply, or why it failed.
pub(crate) type Answer = Result<Reply, StorageError>;

impl Reply {
    /// The answer to a get request.
    pub(crate) fn found(self) -> Result<Option<(PathBuf, bool)>, StorageError> {
        match self {
            Reply::Found(dir, exact) => Ok(Some((dir, exact))),
            Reply::NotFound => Ok(None),
            Reply::Stored | Reply::Identity(..) => Err(StorageError::failed(
                "the runner answered a get with something else",
            )),
        }
    }

    /// The answer to a put request.
    pub(crate) fn stored(self) -> Result<(), StorageError> {
        match self {
            Reply::Stored => Ok(()),
            other => Err(StorageError::failed(format!(
                "the runner answered a put with {other:?}"
            ))),
        }
    }
}

/// The job process's end of the pipe: sends messages to the supervisor and
/// waits for replies to storage requests. Shared by the engine's threads.
pub(crate) struct Pipe<W: Write + Send> {
    out: Mutex<W>,
    next_id: AtomicU64,
    waiting: Mutex<Option<HashMap<u64, mpsc::Sender<Answer>>>>,
}

impl<W: Write + Send> Pipe<W> {
    pub(crate) fn new(out: W) -> Self {
        Pipe {
            out: Mutex::new(out),
            next_id: AtomicU64::new(1),
            waiting: Mutex::new(Some(HashMap::new())),
        }
    }

    /// Sends a message to the supervisor.
    pub(crate) fn send(&self, m: job_message::Message) -> io::Result<()> {
        let msg = pipe::JobMessage {
            message: Some(m),
            ..Default::default()
        };
        let mut out = self.out.lock().unwrap_or_else(|e| e.into_inner());
        write_frame(&mut *out, &msg)
    }

    /// Sends a storage request and waits for its reply.
    pub(crate) fn request(
        &self,
        request: pipe::__buffa::oneof::storage_request::Request,
    ) -> Answer {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = mpsc::channel();
        match self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            Some(waiting) => {
                waiting.insert(id, tx);
            }
            None => return Err(StorageError::failed("the runner closed the pipe")),
        }
        let req = pipe::StorageRequest {
            id,
            request: Some(request),
            ..Default::default()
        };
        self.send(req.into())
            .map_err(|e| StorageError::failed(format!("writing to the runner: {e}")))?;
        rx.recv()
            .unwrap_or_else(|_| Err(StorageError::failed("the runner closed the pipe")))
    }

    /// Reads the supervisor's messages until the pipe closes, routing replies
    /// to the requests waiting for them. Then fails every waiting request.
    pub(crate) fn serve_replies(&self, mut input: impl Read) {
        while let Ok(Some(m)) = read_frame::<pipe::SupervisorMessage>(&mut input) {
            let Some(supervisor_message::Message::Reply(reply)) = m.message else {
                continue;
            };
            let result = match reply.result {
                Some(storage_reply::Result::Found(f)) => {
                    Ok(Reply::Found(PathBuf::from(&f.dir), f.exact))
                }
                Some(storage_reply::Result::NotFound(_)) => Ok(Reply::NotFound),
                Some(storage_reply::Result::Stored(_)) => Ok(Reply::Stored),
                Some(storage_reply::Result::IdentityToken(t)) => {
                    let t = *t;
                    Ok(Reply::Identity(TokenValue(t.token), t.expires_at_ms))
                }
                Some(storage_reply::Result::Error(e)) => Err(from_wire(&e)),
                None => Err(StorageError::failed("empty reply from the runner")),
            };
            let tx = self
                .waiting
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_mut()
                .and_then(|w| w.remove(&reply.id));
            if let Some(tx) = tx {
                let _ = tx.send(result);
            }
        }
        // Dropping the senders wakes every waiting request with an error.
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
}

/// A storage error as it crosses the pipe.
pub(crate) fn to_wire(e: StorageError) -> pipe::StorageError {
    use pipe::storage_error::Kind;
    let kind = match e.kind {
        StorageErrorKind::Unavailable => Kind::KIND_UNAVAILABLE,
        _ => Kind::KIND_FAILED,
    };
    pipe::StorageError {
        kind: kind.into(),
        message: e.message,
        ..Default::default()
    }
}

/// A storage error from the pipe. An unknown kind is a failure.
fn from_wire(e: &pipe::StorageError) -> StorageError {
    use pipe::storage_error::Kind;
    match e.kind {
        buffa::EnumValue::Known(Kind::KIND_UNAVAILABLE) => StorageError::unavailable(&e.message),
        _ => StorageError::failed(&e.message),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip_and_end_cleanly() {
        let msg = pipe::JobDone {
            outcome: kiln_runner_proto::kiln::runner::v1::JobOutcome::JOB_OUTCOME_SUCCESS.into(),
            last_seq: 7,
            ..Default::default()
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &msg).unwrap();
        write_frame(&mut buf, &msg).unwrap();
        let mut r = &buf[..];
        assert_eq!(
            read_frame::<pipe::JobDone>(&mut r).unwrap(),
            Some(msg.clone())
        );
        assert_eq!(read_frame::<pipe::JobDone>(&mut r).unwrap(), Some(msg));
        assert_eq!(read_frame::<pipe::JobDone>(&mut r).unwrap(), None);
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut r = &[0xff, 0xff, 0xff, 0xff][..];
        assert!(read_frame::<pipe::JobDone>(&mut r).is_err());
    }

    #[test]
    fn closing_the_pipe_fails_waiting_requests() {
        let pipe = Pipe::new(Vec::new());
        pipe.serve_replies(&[][..]);
        let r = pipe.request(
            pipe::CacheGet {
                key: "k".into(),
                ..Default::default()
            }
            .into(),
        );
        assert_eq!(r, Err(StorageError::failed("the runner closed the pipe")));
    }
}
