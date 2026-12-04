//! Token accounting and the 200-request stats ring behind `/admin/api/stats`.

use std::collections::{BTreeMap, VecDeque};

use serde_json::{json, Value};

/// Rolling history length.
pub const MAX_EVENTS: usize = 200;
/// Requests per frame served by `?frames=N`.
pub const FRAME_SIZE: usize = 20;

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

    pub fn events(&self) -> Vec<Value> {
        self.events.iter().map(RequestEvent::to_json).collect()
    }

    pub fn models(&self) -> Vec<Value> {
        self.models
            .iter()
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

    pub fn series(&self) -> Vec<Value> {
        self.series
            .iter()
            .map(|(minute, agg)| {
                json!({
                    "minute": gnvipi_store::iso_from_ms(*minute),
                    "requests": agg.requests,
                    "errors": agg.errors,
                    "input_tokens": agg.input_tokens,
                    "output_tokens": agg.output_tokens,
                    "ttfb_avg_ms": agg.ttfb_sum.checked_div(agg.ttfb_count).unwrap_or(0),
                })
            })
            .collect()
    }

    /// Full dashboard payload.
    pub fn to_json(&self) -> Value {
        json!({
            "models": self.models(),
            "series": self.series(),
            "series_by_model": {},
            "events": self.events(),
            "started_at": gnvipi_store::iso_from_ms(self.started_ms),
            "total_frames": self.total_frames(),
        })
    }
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

        let series = stats.series();
        assert_eq!(series.len(), 1);
        assert_eq!(series[0]["requests"], 3);
        assert_eq!(series[0]["errors"], 1);
    }

    #[test]
    fn keeps_only_the_last_two_hundred_events() {
        let mut stats = Stats::new(0);
        for index in 0..250 {
            stats.record(event("a", index as i64 * 1_000, 1, 1, None));
        }
        assert_eq!(stats.events().len(), MAX_EVENTS);
        assert_eq!(stats.total_frames(), 10);
        assert_eq!(stats.frame(0).unwrap().len(), FRAME_SIZE);
        assert_eq!(stats.frame(9).unwrap().len(), FRAME_SIZE);
        assert!(stats.frame(10).is_none());
        // The oldest kept event is index 50.
        assert_eq!(stats.events()[0]["time"], "1970-01-01T00:00:50.000Z");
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
        let payload = stats.to_json();
        assert_eq!(payload["started_at"], "2023-11-14T22:13:20.000Z");
        assert_eq!(payload["total_frames"], 1);
        assert_eq!(payload["series_by_model"], json!({}));
        assert_eq!(payload["events"].as_array().unwrap().len(), 1);
    }
}
