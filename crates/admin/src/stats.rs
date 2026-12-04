//! Stats endpoints.
//!
//! The rolling ring lives in the runtime (#513); this module exposes the
//! documented response shape and the frame-poll contract. With no ring wired,
//! aggregates are empty and frame polls answer 429 as specified.

use serde_json::json;

use crate::http::{json as json_response, Request, Response};
use crate::AdminState;

pub fn stats(_state: &AdminState<'_>, request: &Request) -> Response {
    if let Some(frame) = request.query.get("frames") {
        let frame: i64 = frame.parse().unwrap_or(-1);
        if frame < 0 {
            return crate::http::error(400, "frames must be a non-negative integer");
        }
        return json_response(
            429,
            json!({"error": "stats frame is not ready", "total_frames": 0}),
        )
        .header("Retry-After", "1");
    }
    json_response(
        200,
        json!({
            "models": [],
            "series": [],
            "series_by_model": {},
            "events": [],
            "started_at": "",
            "total_frames": 0,
        }),
    )
}
