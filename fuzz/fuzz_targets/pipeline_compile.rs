//! The pipeline compiler on any text: a pipeline or diagnostics, never a
//! panic.
#![no_main]

use std::sync::Mutex;
use std::sync::OnceLock;

use kiln_cel::Checker;
use libfuzzer_sys::fuzz_target;

static CHECKER: OnceLock<Mutex<Checker>> = OnceLock::new();

fuzz_target!(|data: &[u8]| {
    let Ok(src) = std::str::from_utf8(data) else {
        return;
    };
    let checker = CHECKER.get_or_init(|| Mutex::new(Checker::new(kiln_proto::DESCRIPTOR_SET).unwrap()));
    let mut checker = checker.lock().unwrap_or_else(|e| e.into_inner());
    let _ = kiln_pipeline::compile("p.yaml", src, &mut checker);
});
