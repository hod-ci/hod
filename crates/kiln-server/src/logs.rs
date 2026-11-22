//! Job logs, the simple version (walking-skeleton.md, phase 4): the server
//! keeps each running job's log in memory and writes it to blob storage when
//! the job ends.
//!
//! A job has one log: the setup log, then each step's output, as one byte
//! stream (runner-protocol.md, section 6). Runners send it in chunks with
//! their offset in that stream, and every event carries a sequence number,
//! so a retried batch changes nothing.
//!
//! Limits of this version: the logs of running jobs are lost when the server
//! restarts, and only the server a runner talks to has them. Phase 8 flushes
//! segments while the job runs and fans chunks out across servers.

use std::collections::HashMap;
use std::sync::Mutex;

use kiln_store::OrgId;
use uuid::Uuid;

use crate::blobs::Blobs;

/// An attempt's log is cut off at this size; the rest of its output is
/// dropped, so a runaway job can't fill the server's memory.
pub const MAX_LOG: usize = 64 << 20;
/// What a cut-off log ends with.
const TRUNCATED: &[u8] = b"\nkiln: the log is longer than 64 MiB; the rest was dropped\n";

/// Running jobs' logs.
#[derive(Default)]
pub struct LogHub {
    jobs: Mutex<HashMap<Uuid, JobLog>>,
}

/// One attempt's log and what the server has stored of its events.
#[derive(Debug, Default)]
struct JobLog {
    attempt: i32,
    bytes: Vec<u8>,
    /// Bytes of the job's log stream received, including any dropped past
    /// [`MAX_LOG`]: where the next chunk starts.
    received: u64,
    truncated: bool,
    last_seq: u64,
    /// Step names, by index, for the steps table.
    steps: Vec<String>,
}

/// The blob key of an attempt's complete log.
pub fn blob_key(org: OrgId, job: Uuid, attempt: i32) -> Result<String, crate::Error> {
    Blobs::key(org, &format!("logs/{job}/{attempt}.log"))
}

impl LogHub {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, JobLog>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts an attempt's log, dropping what an earlier attempt left.
    pub fn start(&self, job: Uuid, attempt: i32, steps: Vec<String>) {
        self.lock().insert(
            job,
            JobLog {
                attempt,
                steps,
                ..Default::default()
            },
        );
    }

    /// Whether event `seq` of `job`'s `attempt` is new: not stored yet.
    /// Events arrive in order; [`LogHub::mark`] records one once it is
    /// stored.
    pub fn is_new(&self, job: Uuid, attempt: i32, seq: u64) -> bool {
        let mut jobs = self.lock();
        let log = jobs.entry(job).or_default();
        if log.attempt != attempt {
            // Unknown here: the server restarted, or another server
            // dispatched it. What came before is gone.
            *log = JobLog {
                attempt,
                ..Default::default()
            };
        }
        seq > log.last_seq
    }

    /// Records event `seq` of `job` as stored.
    pub fn mark(&self, job: Uuid, seq: u64) {
        if let Some(log) = self.lock().get_mut(&job) {
            log.last_seq = log.last_seq.max(seq);
        }
    }

    /// The last event sequence number stored for `job`.
    pub fn last_seq(&self, job: Uuid) -> u64 {
        self.lock().get(&job).map_or(0, |l| l.last_seq)
    }

    /// Adds a chunk at `offset` in `job`'s log stream. A chunk overlapping
    /// what is already there adds only its new bytes. Returns how much of
    /// the stream has been received.
    pub fn append(&self, job: Uuid, offset: u64, data: &[u8]) -> u64 {
        let mut jobs = self.lock();
        let log = jobs.entry(job).or_default();
        let new = if offset <= log.received {
            let skip = usize::try_from(log.received - offset).unwrap_or(usize::MAX);
            data.get(skip..).unwrap_or_default()
        } else {
            // A gap: bytes before it were lost (a server restart). Keep
            // what arrives rather than nothing.
            data
        };
        log.received = log.received.max(offset) + new.len() as u64;
        if log.truncated {
            return log.received;
        }
        let room = MAX_LOG.saturating_sub(log.bytes.len());
        if new.len() <= room {
            log.bytes.extend_from_slice(new);
        } else {
            log.bytes.extend_from_slice(&new[..room]);
            log.bytes.extend_from_slice(TRUNCATED);
            log.truncated = true;
        }
        log.received
    }

    /// The length of `job`'s log so far, as stored.
    pub fn len(&self, job: Uuid) -> u64 {
        self.lock().get(&job).map_or(0, |l| l.bytes.len() as u64)
    }

    /// The name of step `idx` of `job`, if known.
    pub fn step_name(&self, job: Uuid, idx: u32) -> String {
        self.lock()
            .get(&job)
            .and_then(|l| l.steps.get(idx as usize).cloned())
            .unwrap_or_default()
    }

    /// `job`'s `attempt`'s log from `offset`, if the server has it in
    /// memory.
    pub fn read(&self, job: Uuid, attempt: i32, offset: u64) -> Option<Vec<u8>> {
        let jobs = self.lock();
        let log = jobs.get(&job).filter(|l| l.attempt == attempt)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(log.bytes.len());
        Some(log.bytes[start..].to_vec())
    }

    /// Forgets `job`'s log if it is `attempt`'s, once it is in blob storage.
    pub fn remove(&self, job: Uuid, attempt: i32) {
        let mut jobs = self.lock();
        if jobs.get(&job).is_some_and(|l| l.attempt == attempt) {
            jobs.remove(&job);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_build_one_log_and_retries_change_nothing() {
        let hub = LogHub::default();
        let job = Uuid::now_v7();
        hub.start(job, 1, vec!["build".into()]);
        assert!(hub.is_new(job, 1, 1));
        assert_eq!(hub.append(job, 0, b"hello "), 6);
        hub.mark(job, 1);
        assert!(hub.is_new(job, 1, 2));
        assert_eq!(hub.append(job, 6, b"world\n"), 12);
        hub.mark(job, 2);
        // A retried batch: the same sequence numbers and offsets.
        assert!(!hub.is_new(job, 1, 2));
        assert_eq!(hub.append(job, 6, b"world\n"), 12);
        // An overlapping chunk adds only what's new.
        assert_eq!(hub.append(job, 6, b"world\nmore"), 16);
        assert_eq!(hub.read(job, 1, 6).unwrap(), b"world\nmore");
        assert_eq!(hub.read(job, 1, 99).unwrap(), b"");
        assert_eq!(hub.step_name(job, 0), "build");
        assert_eq!(hub.step_name(job, 5), "");
        assert_eq!(hub.last_seq(job), 2);
        // An event that wasn't stored (its write failed) is still new.
        assert!(hub.is_new(job, 1, 3));
        assert!(hub.is_new(job, 1, 3));
        // Another attempt's log isn't this one's.
        assert!(hub.read(job, 2, 0).is_none());

        // Another attempt starts over.
        assert!(hub.is_new(job, 2, 1));
        assert_eq!(hub.len(job), 0);
        hub.remove(job, 1);
        hub.append(job, 0, b"again");
        assert_eq!(
            hub.read(job, 2, 0).unwrap(),
            b"again",
            "another attempt's remove"
        );
        hub.remove(job, 2);
        assert!(hub.read(job, 2, 0).is_none());
    }

    #[test]
    fn a_log_is_cut_off_at_the_limit() {
        let hub = LogHub::default();
        let job = Uuid::now_v7();
        hub.start(job, 1, vec![]);
        let big = vec![b'x'; MAX_LOG - 2];
        assert_eq!(hub.append(job, 0, &big), big.len() as u64);
        let n = big.len() as u64;
        assert_eq!(hub.append(job, n, b"abcd"), n + 4);
        // Chunks after the cut keep counting, so offsets still line up.
        assert_eq!(hub.append(job, n + 4, b"ef"), n + 6);
        let log = hub.read(job, 1, 0).unwrap();
        assert_eq!(log.len(), MAX_LOG + TRUNCATED.len());
        assert!(log.ends_with(TRUNCATED));
        assert_eq!(&log[MAX_LOG - 2..MAX_LOG], b"ab");
    }
}
