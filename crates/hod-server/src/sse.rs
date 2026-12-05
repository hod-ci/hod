//! What every Server-Sent Events stream the API serves shares.

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use axum::response::{IntoResponse, Response};

/// Where a reconnecting client resumes: the `Last-Event-ID` it sends back
/// (the `id` of the last event it got), if that is a number.
pub(crate) fn last_event_id(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse().ok())
}

/// A stream as a response. nginx buffers responses unless told not to,
/// and a buffered stream arrives in lumps, if at all.
pub(crate) fn response(sse: impl IntoResponse) -> Response {
    (
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        sse,
    )
        .into_response()
}
