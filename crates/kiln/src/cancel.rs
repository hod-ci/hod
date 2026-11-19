//! Cancelling on Ctrl-C, SIGTERM and SIGHUP, for `kiln run` and
//! `kiln runner job`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use kiln_executor::Docker;

/// On the first signal, sets `cancel` and removes this process's containers:
/// steps in containers end when their container goes, even if the signal
/// didn't reach the docker CLI. A second signal exits at once with 130.
/// `interactive` prints a hint for a person at a terminal.
pub(crate) fn on_interrupt(
    cancel: Arc<AtomicBool>,
    docker: Docker,
    interactive: bool,
) -> Result<(), ctrlc::Error> {
    let presses = AtomicUsize::new(0);
    ctrlc::set_handler(move || {
        if presses.fetch_add(1, Ordering::SeqCst) == 0 {
            cancel.store(true, Ordering::SeqCst);
            let docker = docker.clone();
            std::thread::spawn(move || docker.remove_own_containers());
            if interactive {
                eprintln!(
                    "\nkiln: cancelling; press Ctrl-C again to exit now (containers may be left running)"
                );
            }
        } else {
            std::process::exit(130);
        }
    })
}
