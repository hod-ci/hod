//! What the server decodes from runners and the database: any bytes decode
//! to a message or an error, never a panic.
#![no_main]

use buffa::Message;
use hod_pipeline::ir;
use hod_runner_proto::hod::runner::v1 as rp;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let _ = rp::SyncRequest::decode_from_slice(data);
    let _ = rp::PushJobEventsRequest::decode_from_slice(data);
    let _ = rp::CompleteJobRequest::decode_from_slice(data);
    let _ = ir::Pipeline::decode_from_slice(data);
    let _ = ir::Event::decode_from_slice(data);
});
