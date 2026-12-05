//! Stats endpoint: serves the rolling D1 ring and frame polls.

use serde_json::json;

use gnvipi_store::{recent_stats, StatsEvent};
use gnvipi_telemetry::{RequestEvent, Stats};

use crate::http::{json as json_response, Request, Response};
use crate::AdminState;

fn to_event(row: &StatsEvent) -> RequestEvent {
    RequestEvent {
        time_ms: row.ts_ms,
        model: row.model.clone(),
        input_tokens: row.input_tokens.max(0) as u64,
        output_tokens: row.output_tokens.max(0) as u64,
        ms: row.ms.max(0) as u64,
        ttfb_ms: row.ttfb_ms.max(0) as u64,
        streamed: row.streamed,
        error: row.error.clone(),
    }
}

async fn load(state: &AdminState<'_>) -> Result<Stats, Response> {
    let rows = recent_stats(state.db, gnvipi_store::MAX_STATS_EVENTS)
        .await
        .map_err(|error| crate::http::error(500, error.to_string()))?;
    let started = rows.first().map(|row| row.ts_ms).unwrap_or(state.now_ms);
    let mut stats = Stats::new(started);
    for row in &rows {
        stats.record(to_event(row));
    }
    Ok(stats)
}

pub async fn stats(state: &AdminState<'_>, request: &Request) -> Response {
    let stats = match load(state).await {
        Ok(stats) => stats,
        Err(response) => return response,
    };
    if let Some(raw) = request.query.get("frames") {
        let frame: u64 = match raw.parse() {
            Ok(frame) => frame,
            Err(_) => return crate::http::error(400, "frames must be a non-negative integer"),
        };
        let total = stats.total_frames();
        return match stats.frame(frame) {
            Some(events) => json_response(
                200,
                json!({"frame": frame, "total_frames": total, "events": events}),
            ),
            None => json_response(
                429,
                json!({"error": "stats frame is not ready", "total_frames": total}),
            )
            .header("Retry-After", "1"),
        };
    }
    json_response(200, stats.to_json(state.now_ms))
}
