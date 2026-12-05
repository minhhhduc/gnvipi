//! Request-stats persistence (200-event ring in D1).

use crate::sql::{boolean, integer, opt_text, text, Database, DbError, Row, SqlValue};

/// Maximum retained request events.
pub const MAX_EVENTS: i64 = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatsEvent {
    pub ts_ms: i64,
    pub ts: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub ms: i64,
    pub ttfb_ms: i64,
    pub streamed: bool,
    pub error: Option<String>,
}

pub async fn record_stats(db: &dyn Database, event: &StatsEvent) -> Result<(), DbError> {
    db.execute(
        "INSERT INTO stats_events
            (ts_ms, ts, model, input_tokens, output_tokens, ms, ttfb_ms, streamed, error)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9)",
        &[
            SqlValue::Integer(event.ts_ms),
            event.ts.clone().into(),
            event.model.clone().into(),
            SqlValue::Integer(event.input_tokens),
            SqlValue::Integer(event.output_tokens),
            SqlValue::Integer(event.ms),
            SqlValue::Integer(event.ttfb_ms),
            event.streamed.into(),
            event.error.clone().into(),
        ],
    )
    .await?;
    db.execute(
        "DELETE FROM stats_events
         WHERE id <= (SELECT COALESCE(MAX(id), 0) - ?1 FROM stats_events)",
        &[SqlValue::Integer(MAX_EVENTS)],
    )
    .await?;
    Ok(())
}

pub async fn recent_stats(db: &dyn Database, limit: i64) -> Result<Vec<StatsEvent>, DbError> {
    let rows = db
        .query(
            "SELECT ts_ms, ts, model, input_tokens, output_tokens, ms, ttfb_ms, streamed, error
             FROM (SELECT * FROM stats_events ORDER BY id DESC LIMIT ?1) ORDER BY id ASC",
            &[SqlValue::Integer(limit.clamp(1, MAX_EVENTS))],
        )
        .await?;
    Ok(rows.iter().map(row_to_event).collect())
}

fn row_to_event(row: &Row) -> StatsEvent {
    StatsEvent {
        ts_ms: integer(row, "ts_ms"),
        ts: text(row, "ts"),
        model: text(row, "model"),
        input_tokens: integer(row, "input_tokens"),
        output_tokens: integer(row, "output_tokens"),
        ms: integer(row, "ms"),
        ttfb_ms: integer(row, "ttfb_ms"),
        streamed: boolean(row, "streamed"),
        error: opt_text(row, "error"),
    }
}
