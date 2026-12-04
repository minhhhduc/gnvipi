//! Headless chrome-pool endpoints. This build has no browser lifecycle, so it
//! reports the documented `enabled:false` state instead of pretending to own
//! worker processes.

use serde_json::json;

use crate::auth::Access;
use crate::http::{error, json as json_response, Response};
use crate::AdminState;

pub fn status(_state: &AdminState<'_>, _access: &Access) -> Response {
    json_response(
        200,
        json!({
            "enabled": false,
            "state": "disabled",
            "chromes": [],
            "ready": 0,
        }),
    )
}

pub fn control(_state: &AdminState<'_>, access: &Access) -> Response {
    if !access.is_admin() {
        return error(403, "admin role required");
    }
    error(503, "chrome lifecycle is unavailable in this build")
}
