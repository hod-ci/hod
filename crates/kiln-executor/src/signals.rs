//! Cancelling on Ctrl-C, SIGTERM and SIGHUP, for `kiln local run` and
//! `kiln-runner job`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use crate::{Docker, Host};

/// On the first signal, sets `cancel`, passes the signal on to host steps
/// (each runs in a process group of its own, which a terminal's Ctrl-C
/// doesn't reach) and removes this process's containers: steps in
/// containers end when their container goes, even if the signal didn't
/// reach the docker CLI. A second signal kills host steps and exits at once
/// with 130.
/// `interactive` prints a hint for a person at a terminal. With
/// `kill_after`, host steps still running that long after the first signal
/// get SIGKILL: the runner's job process, whose supervisor SIGKILLs only the
/// job process's own group once the cancel grace is over, never the steps'
/// groups (Buildkite's signal grace, just inside its cancel grace).
pub fn on_interrupt(
    cancel: Arc<AtomicBool>,
    docker: Docker,
    interactive: bool,
    kill_after: Option<Duration>,
) -> Result<(), ctrlc::Error> {
    let presses = AtomicUsize::new(0);
    ctrlc::set_handler(move || {
        if presses.fetch_add(1, Ordering::SeqCst) == 0 {
            cancel.store(true, Ordering::SeqCst);
            match kill_after {
                Some(after) => stop_host_steps(after),
                None => Host::interrupt_all(false),
            }
            let docker = docker.clone();
            std::thread::spawn(move || docker.remove_own_containers());
            if interactive {
                eprintln!(
                    "\nkiln: cancelling; press Ctrl-C again to exit now (containers may be left running)"
                );
            }
        } else {
            Host::interrupt_all(true);
            std::process::exit(130);
        }
    })
}

/// Stops every running host step: SIGTERM now, SIGKILL to what is still
/// running `after` that (bug sweep 2026-11-29, #22).
pub fn stop_host_steps(after: Duration) {
    Host::interrupt_all(false);
    std::thread::spawn(move || {
        std::thread::sleep(after);
        Host::interrupt_all(true);
    });
}
