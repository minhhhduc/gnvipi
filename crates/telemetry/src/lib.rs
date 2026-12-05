//! Token accounting and the 200-request stats ring behind `/admin/api/stats`.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{json, Value};

/// Rolling history length.
pub const MAX_EVENTS: usize = 200;
/// Requests per frame served by `?frames=N`.
pub const FRAME_SIZE: usize = 20;
/// Minutes the dashboard series covers, zero-filled (Go: `Series(60)`).
pub const SERIES_MINUTES: i64 = 60;

/// Heuristic token estimate used when an upstream omits usage: four characters
/// per token, and any non-empty text costs at least one token.
pub fn estimate_tokens(text: &str) -> u64 {
    let chars = text.chars().count() as u64;
    if chars == 0 {
        0
    } else {
        chars.div_ceil(4).max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestEvent {
    pub time_ms: i64,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub ms: u64,
    pub ttfb_ms: u64,
    pub streamed: bool,
    pub error: Option<String>,
}

impl RequestEvent {
    fn to_json(&self) -> Value {
        let mut value = json!({
            "time": gnvipi_store::iso_from_ms(self.time_ms),
            "model": self.model,
            "input_tokens": self.input_tokens,
            "output_tokens": self.output_tokens,
            "ms": self.ms,
            "ttfb_ms": self.ttfb_ms,
            "streamed": self.streamed,
        });
        if let Some(error) = &self.error {
            if let Some(object) = value.as_object_mut() {
                object.insert("error".into(), error.clone().into());
            }
        }
        value
    }
}

#[derive(Debug, Clone, Default)]
struct ModelAgg {
    requests: u64,
    errors: u64,
    streamed: u64,
    input_tokens: u64,
    output_tokens: u64,
    total_ms: u64,
    last_ms: u64,
    first_ok: Option<i64>,
    last_ok: Option<i64>,
    ttfb_sum: u64,
    ttfb_count: u64,
    ttfb_last: u64,
    ttfb_min: u64,
    ttfb_max: u64,
    series: BTreeMap<i64, MinuteAgg>,
}

#[derive(Debug, Clone, Default)]
struct MinuteAgg {
    requests: u64,
    errors: u64,
    input_tokens: u64,
    output_tokens: u64,
    ttfb_sum: u64,
    ttfb_count: u64,
}

#[derive(Debug)]
pub struct Stats {
    started_ms: i64,
    events: VecDeque<RequestEvent>,
    models: BTreeMap<String, ModelAgg>,
    series: BTreeMap<i64, MinuteAgg>,
}

impl Stats {
    pub fn new(started_ms: i64) -> Self {
        Self {
            started_ms,
            events: VecDeque::with_capacity(MAX_EVENTS),
            models: BTreeMap::new(),
            series: BTreeMap::new(),
        }
    }

    pub fn record(&mut self, event: RequestEvent) {
        let minute = event.time_ms.div_euclid(60_000) * 60_000;
        let model = self.models.entry(event.model.clone()).or_default();
        model.requests += 1;
        model.streamed += u64::from(event.streamed);
        model.input_tokens += event.input_tokens;
        model.output_tokens += event.output_tokens;
        model.total_ms += event.ms;
        model.last_ms = event.ms;
        if event.error.is_none() {
            model.first_ok.get_or_insert(event.time_ms);
            model.last_ok = Some(event.time_ms);
        } else {
            model.errors += 1;
        }
        model.ttfb_sum += event.ttfb_ms;
        model.ttfb_count += 1;
        model.ttfb_last = event.ttfb_ms;
        model.ttfb_min = if model.ttfb_min == 0 {
            event.ttfb_ms
        } else {
            model.ttfb_min.min(event.ttfb_ms)
        };
        model.ttfb_max = model.ttfb_max.max(event.ttfb_ms);

        let model_minute = self
            .models
            .get_mut(&event.model)
            .expect("model just inserted")
            .series
            .entry(minute)
            .or_default();
        model_minute.requests += 1;
        model_minute.input_tokens += event.input_tokens;
        model_minute.output_tokens += event.output_tokens;
        model_minute.ttfb_sum += event.ttfb_ms;
        model_minute.ttfb_count += 1;
        if event.error.is_some() {
            model_minute.errors += 1;
        }

        let minute_agg = self.series.entry(minute).or_default();
        minute_agg.requests += 1;
        minute_agg.input_tokens += event.input_tokens;
        minute_agg.output_tokens += event.output_tokens;
        minute_agg.ttfb_sum += event.ttfb_ms;
        minute_agg.ttfb_count += 1;
        if event.error.is_some() {
            minute_agg.errors += 1;
        }

        self.events.push_back(event);
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    pub fn total_frames(&self) -> u64 {
        self.events.len().div_ceil(FRAME_SIZE) as u64
    }

    /// Frame `index` counts from 0 (oldest). Returns `None` past the last frame.
    pub fn frame(&self, index: u64) -> Option<Vec<Value>> {
        if index >= self.total_frames() {
            return None;
        }
        let start = index as usize * FRAME_SIZE;
        Some(
            self.events
                .iter()
                .skip(start)
                .take(FRAME_SIZE)
                .map(RequestEvent::to_json)
                .collect(),
        )
    }

    /// Newest first, like the Go dashboard (`Events(200)`).
    pub fn events(&self, limit: usize) -> Vec<Value> {
        self.events
            .iter()
            .rev()
            .take(limit)
            .map(RequestEvent::to_json)
            .collect()
    }

    pub fn models(&self) -> Vec<Value> {
        let mut rows: Vec<(&String, &ModelAgg)> = self.models.iter().collect();
        rows.sort_by(|a, b| b.1.requests.cmp(&a.1.requests).then_with(|| a.0.cmp(b.0)));
        rows
            .into_iter()
            .map(|(name, agg)| {
                json!({
                    "model": name,
                    "requests": agg.requests,
                    "errors": agg.errors,
                    "streamed": agg.streamed,
                    "input_tokens": agg.input_tokens,
                    "output_tokens": agg.output_tokens,
                    "first_ok": agg.first_ok.map(gnvipi_store::iso_from_ms),
                    "last_ok": agg.last_ok.map(gnvipi_store::iso_from_ms),
                    "avg_ms": agg.total_ms.checked_div(agg.requests).unwrap_or(0),
                    "last_ms": agg.last_ms,
                    "ttfb_avg_ms": agg.ttfb_sum.checked_div(agg.ttfb_count).unwrap_or(0),
                    "ttfb_last_ms": agg.ttfb_last,
                    "ttfb_min_ms": agg.ttfb_min,
                    "ttfb_max_ms": agg.ttfb_max,
                })
            })
            .collect()
    }

    /// Last `minutes` minutes, zero-filled and oldest first, anchored at
    /// `now_ms` — the Go dashboard's `fillSeries`.
    pub fn series(&self, minutes: i64, now_ms: i64) -> Vec<Value> {
        fill_series(&self.series, minutes, now_ms)
    }

    /// The same window per model. Only models with traffic appear.
    pub fn model_series(&self, minutes: i64, now_ms: i64) -> Value {
        let mut out = serde_json::Map::new();
        for (model, agg) in &self.models {
            out.insert(model.clone(), Value::Array(fill_series(&agg.series, minutes, now_ms)));
        }
        Value::Object(out)
    }

    /// Full dashboard payload.
    pub fn to_json(&self, now_ms: i64) -> Value {
        json!({
            "models": self.models(),
            "series": self.series(SERIES_MINUTES, now_ms),
            "series_by_model": self.model_series(SERIES_MINUTES, now_ms),
            "events": self.events(MAX_EVENTS),
            "started_at": gnvipi_store::iso_from_ms(self.started_ms),
            "total_frames": self.total_frames(),
        })
    }
}

fn fill_series(series: &BTreeMap<i64, MinuteAgg>, minutes: i64, now_ms: i64) -> Vec<Value> {
    let minutes = minutes.clamp(1, SERIES_MINUTES);
    let now = now_ms.div_euclid(60_000) * 60_000;
    (0..minutes)
        .map(|index| {
            let minute = now - (minutes - 1 - index) * 60_000;
            let agg = series.get(&minute).cloned().unwrap_or_default();
            json!({
                "minute": gnvipi_store::iso_from_ms(minute),
                "requests": agg.requests,
                "errors": agg.errors,
                "input_tokens": agg.input_tokens,
                "output_tokens": agg.output_tokens,
                "ttfb_avg_ms": agg.ttfb_sum.checked_div(agg.ttfb_count).unwrap_or(0),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(model: &str, time_ms: i64, ms: u64, ttfb: u64, error: Option<&str>) -> RequestEvent {
        RequestEvent {
            time_ms,
            model: model.into(),
            input_tokens: 10,
            output_tokens: 5,
            ms,
            ttfb_ms: ttfb,
            streamed: true,
            error: error.map(str::to_owned),
        }
    }

    #[test]
    fn estimates_tokens_by_characters() {
        assert_eq!(estimate_tokens(""), 0);
        assert_eq!(estimate_tokens("a"), 1);
        assert_eq!(estimate_tokens("abcd"), 1);
        assert_eq!(estimate_tokens("abcde"), 2);
        assert_eq!(estimate_tokens("🦀🦀"), 1);
    }

    #[test]
    fn aggregates_models_and_minutes() {
        let mut stats = Stats::new(0);
        stats.record(event("a", 60_000, 100, 10, None));
        stats.record(event("a", 61_000, 300, 30, Some("boom")));
        stats.record(event("b", 61_500, 50, 5, None));

        let models = stats.models();
        let a = models.iter().find(|m| m["model"] == "a").unwrap();
        assert_eq!(a["requests"], 2);
        assert_eq!(a["errors"], 1);
        assert_eq!(a["streamed"], 2);
        assert_eq!(a["input_tokens"], 20);
        assert_eq!(a["output_tokens"], 10);
        assert_eq!(a["avg_ms"], 200);
        assert_eq!(a["last_ms"], 300);
        assert_eq!(a["ttfb_avg_ms"], 20);
        assert_eq!(a["ttfb_min_ms"], 10);
        assert_eq!(a["ttfb_max_ms"], 30);
        assert_eq!(a["first_ok"], "1970-01-01T00:01:00.000Z");

        // Anchored at the last event's minute, the window is 60 buckets wide.
        let series = stats.series(SERIES_MINUTES, 61_500);
        assert_eq!(series.len(), SERIES_MINUTES as usize);
        assert_eq!(series[59]["requests"], 3);
        assert_eq!(series[59]["errors"], 1);
        assert_eq!(series[0]["requests"], 0, "quiet minutes are zero-filled");
        assert_eq!(series[59]["minute"], "1970-01-01T00:01:00.000Z");
    }

    #[test]
    fn keeps_only_the_last_two_hundred_events() {
        let mut stats = Stats::new(0);
        for index in 0..250 {
            stats.record(event("a", index as i64 * 1_000, 1, 1, None));
        }
        assert_eq!(stats.events(MAX_EVENTS).len(), MAX_EVENTS);
        assert_eq!(stats.total_frames(), 10);
        assert_eq!(stats.frame(0).unwrap().len(), FRAME_SIZE);
        assert_eq!(stats.frame(9).unwrap().len(), FRAME_SIZE);
        assert!(stats.frame(10).is_none());
        // Newest first, like the Go dashboard; the oldest kept event is index 50.
        let events = stats.events(MAX_EVENTS);
        assert_eq!(events[0]["time"], "1970-01-01T00:04:09.000Z");
        assert_eq!(events[MAX_EVENTS - 1]["time"], "1970-01-01T00:00:50.000Z");
    }

    #[test]
    fn partial_last_frame_is_served() {
        let mut stats = Stats::new(0);
        for index in 0..21 {
            stats.record(event("a", index, 1, 1, None));
        }
        assert_eq!(stats.total_frames(), 2);
        assert_eq!(stats.frame(1).unwrap().len(), 1);
    }

    #[test]
    fn dashboard_payload_carries_every_section() {
        let mut stats = Stats::new(1_700_000_000_000);
        stats.record(event("a", 1_700_000_001_000, 10, 2, None));
        let payload = stats.to_json(1_700_000_001_000);
        assert_eq!(payload["started_at"], "2023-11-14T22:13:20.000Z");
        assert_eq!(payload["total_frames"], 1);
        assert_eq!(payload["events"].as_array().unwrap().len(), 1);
        let series = payload["series"].as_array().unwrap();
        assert_eq!(series.len(), SERIES_MINUTES as usize);
        assert_eq!(series.last().unwrap()["requests"], 1);
        let by_model = payload["series_by_model"].as_object().unwrap();
        let model = by_model["a"].as_array().unwrap();
        assert_eq!(model.len(), SERIES_MINUTES as usize);
        assert_eq!(model.last().unwrap()["requests"], 1);
        assert!(by_model.get("missing").is_none());
    }
}
