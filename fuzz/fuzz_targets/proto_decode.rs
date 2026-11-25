//! What the server decodes from runners and the database: any bytes decode
//! to a message or an error, never a panic.
#![no_main]

use buffa::Message;
use kiln_pipeline::ir;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = ir::SyncRequest::decode_from_slice(data);
    let _ = ir::PushJobEventsRequest::decode_from_slice(data);
    let _ = ir::CompleteJobRequest::decode_from_slice(data);
    let _ = ir::Pipeline::decode_from_slice(data);
    let _ = ir::Event::decode_from_slice(data);
});
