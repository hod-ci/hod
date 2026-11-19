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

    /// Whether event `seq` of `job`'s `attempt` is new, and if so records it
    /// as stored. Events arrive in order, so this is the last one stored.
    pub fn accept(&self, job: Uuid, attempt: i32, seq: u64) -> bool {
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
        if seq <= log.last_seq {
            return false;
        }
        log.last_seq = seq;
        true
    }

    /// The last event sequence number stored for `job`.
    pub fn last_seq(&self, job: Uuid) -> u64 {
        self.lock().get(&job).map_or(0, |l| l.last_seq)
    }

    /// Adds a chunk at `offset` in `job`'s log. A chunk overlapping what is
    /// already there adds only its new bytes. Returns the log's length.
    pub fn append(&self, job: Uuid, offset: u64, data: &[u8]) -> u64 {
        let mut jobs = self.lock();
        let log = jobs.entry(job).or_default();
        let len = log.bytes.len() as u64;
        if offset <= len {
            let skip = usize::try_from(len - offset).unwrap_or(usize::MAX);
            if skip < data.len() {
                log.bytes.extend_from_slice(&data[skip..]);
            }
        } else {
            // A gap: bytes before it were lost (a server restart). Keep
            // what arrives rather than nothing.
            log.bytes.extend_from_slice(data);
        }
        log.bytes.len() as u64
    }

    /// The length of `job`'s log so far.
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

    /// `job`'s log from `offset`, if the server has it in memory.
    pub fn read(&self, job: Uuid, offset: u64) -> Option<Vec<u8>> {
        let jobs = self.lock();
        let log = jobs.get(&job)?;
        let start = usize::try_from(offset)
            .unwrap_or(usize::MAX)
            .min(log.bytes.len());
        Some(log.bytes[start..].to_vec())
    }

    /// Removes `job`'s log, to write it to blob storage, if it is `attempt`'s.
    pub fn take(&self, job: Uuid, attempt: i32) -> Option<Vec<u8>> {
        let mut jobs = self.lock();
        if jobs.get(&job).is_some_and(|l| l.attempt == attempt) {
            return jobs.remove(&job).map(|l| l.bytes);
        }
        None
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
        assert!(hub.accept(job, 1, 1));
        assert_eq!(hub.append(job, 0, b"hello "), 6);
        assert!(hub.accept(job, 1, 2));
        assert_eq!(hub.append(job, 6, b"world\n"), 12);
        // A retried batch: the same sequence numbers and offsets.
        assert!(!hub.accept(job, 1, 2));
        assert_eq!(hub.append(job, 6, b"world\n"), 12);
        // An overlapping chunk adds only what's new.
        assert_eq!(hub.append(job, 6, b"world\nmore"), 16);
        assert_eq!(hub.read(job, 6).unwrap(), b"world\nmore");
        assert_eq!(hub.read(job, 99).unwrap(), b"");
        assert_eq!(hub.step_name(job, 0), "build");
        assert_eq!(hub.step_name(job, 5), "");
        assert_eq!(hub.last_seq(job), 2);

        // Another attempt starts over.
        assert!(hub.accept(job, 2, 1));
        assert_eq!(hub.len(job), 0);
        assert!(hub.take(job, 1).is_none());
        hub.append(job, 0, b"again");
        assert_eq!(hub.take(job, 2).unwrap(), b"again");
        assert!(hub.read(job, 0).is_none());
    }
}
