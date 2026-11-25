//! Every forge's webhook parser, on any bytes and event name: a hook or an
//! error, never a panic. The first byte picks the event.
#![no_main]

use kiln_forge::{Forge, Forgejo, GitLab};
use libfuzzer_sys::fuzz_target;

const EVENTS: [&str; 9] = [
    "push",
    "pull_request",
    "tag_push",
    "merge_request",
    "check_run",
    "check_suite",
    "installation",
    "ping",
    "note",
];

fuzz_target!(|data: &[u8]| {
    let Some((&pick, body)) = data.split_first() else {
        return;
    };
    let event = EVENTS[usize::from(pick) % EVENTS.len()];
    let forgejo = Forgejo::new("http://127.0.0.1", "t", "secret");
    let gitlab =
        GitLab::new("http://127.0.0.1", "t", Some("a-secret-token-of-32-characters!!"), None).unwrap();
    let _ = forgejo.parse(event, body);
    let _ = gitlab.parse(event, body);
});
