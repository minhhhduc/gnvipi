//! Port of `internal/gateway/sse`: the gateway's shared Server-Sent Events
//! reader and writer.
//!
//! The parser follows the HTML event-stream grammar used by the Go package:
//! LF, CRLF and lone-CR line endings; `event:`, `data:`, `id:` and `retry:`
//! fields with at most one space stripped after the colon; `:` comment lines;
//! dispatch on an empty line; multi-line `data:` joined with `\n`; and a
//! truncated stream still yielding whatever it buffered. There is no line
//! length limit.

use std::io::{self, BufRead};

/// One dispatched SSE event. `event_type` is empty for unnamed events,
/// `data` joins the `data:` lines with `\n`, `retry` is milliseconds (0 when
/// absent or unparsable).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Event {
    pub event_type: String,
    pub data: String,
    pub id: String,
    pub retry: u32,
}

impl Event {
    /// Reports whether this is the OpenAI stream terminator: the unnamed
    /// event whose data is the literal `[DONE]`.
    pub fn is_done(&self) -> bool {
        self.event_type.is_empty() && self.data == "[DONE]"
    }
}

/// Parses an SSE stream from any [`BufRead`].
pub struct EventReader<R: BufRead> {
    inner: R,
    pending: Option<u8>,
}

impl<R: BufRead> EventReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            pending: None,
        }
    }

    /// Returns the next event, or `None` once the stream ended cleanly.
    pub fn next_event(&mut self) -> io::Result<Option<Event>> {
        let mut builder = EventBuilder::default();
        loop {
            let (line, eof) = self.next_line()?;
            if !line.is_empty() {
                builder.apply(&line);
            }
            if eof {
                // A stream that ends mid-event still yields its content.
                return Ok(if builder.pending {
                    Some(builder.event)
                } else {
                    None
                });
            }
            if line.is_empty() && builder.pending {
                return Ok(Some(builder.event));
            }
        }
    }

    fn read_byte(&mut self) -> io::Result<Option<u8>> {
        if let Some(byte) = self.pending.take() {
            return Ok(Some(byte));
        }
        let mut buf = [0u8; 1];
        loop {
            match self.inner.read(&mut buf) {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(buf[0])),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    }

    /// Reads one line with its terminator removed. Returns `(line, eof)`;
    /// `eof` is true when the stream ended before a terminator, in which case
    /// the line still carries the trailing content.
    fn next_line(&mut self) -> io::Result<(String, bool)> {
        let mut out = Vec::new();
        loop {
            match self.read_byte()? {
                None => return Ok((String::from_utf8_lossy(&out).into_owned(), true)),
                Some(b'\n') => {
                    return Ok((String::from_utf8_lossy(&out).into_owned(), false));
                }
                Some(b'\r') => match self.read_byte()? {
                    None => return Ok((String::from_utf8_lossy(&out).into_owned(), true)),
                    Some(b'\n') => {
                        return Ok((String::from_utf8_lossy(&out).into_owned(), false));
                    }
                    Some(next) => {
                        // Lone CR: the peeked byte starts the next line.
                        self.pending = Some(next);
                        return Ok((String::from_utf8_lossy(&out).into_owned(), false));
                    }
                },
                Some(byte) => out.push(byte),
            }
        }
    }
}

#[derive(Default)]
struct EventBuilder {
    event: Event,
    pending: bool,
    data_seen: bool,
}

impl EventBuilder {
    fn apply(&mut self, line: &str) {
        if line.starts_with(':') {
            return; // comment line: ignored, and does not open an event
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event.event_type = value.to_owned(),
            "data" => {
                if self.data_seen {
                    self.event.data.push('\n');
                }
                self.event.data.push_str(value);
                self.data_seen = true;
            }
            "id" => self.event.id = value.to_owned(),
            "retry" => {
                if let Ok(parsed) = value.parse::<u32>() {
                    self.event.retry = parsed;
                }
            }
            _ => {}
        }
        self.pending = true;
    }
}

/// Formats one event exactly as the Go writer does: `event:` when named, one
/// `data:` line per line of data (CRLF and lone CR normalized), `id:` and
/// `retry:` when set, then the blank dispatch line.
pub fn format_event(event: &Event) -> String {
    let mut out = String::new();
    if !event.event_type.is_empty() {
        push_field(&mut out, "event", &event.event_type);
    }
    let normalized = event.data.replace("\r\n", "\n").replace('\r', "\n");
    for line in normalized.split('\n') {
        push_field(&mut out, "data", line);
    }
    if !event.id.is_empty() {
        push_field(&mut out, "id", &event.id);
    }
    if event.retry > 0 {
        out.push_str(&format!("retry: {}\n", event.retry));
    }
    out.push('\n');
    out
}

/// Formats an SSE comment line (the keepalive form).
pub fn format_comment(text: &str) -> String {
    format!(": {text}\n")
}

fn push_field(out: &mut String, field: &str, value: &str) {
    out.push_str(field);
    out.push_str(": ");
    out.push_str(value);
    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn events(input: &str) -> Vec<Event> {
        let mut reader = EventReader::new(Cursor::new(input.as_bytes().to_vec()));
        let mut out = Vec::new();
        while let Some(event) = reader.next_event().expect("parse") {
            out.push(event);
        }
        out
    }

    #[test]
    fn parses_a_single_event() {
        assert_eq!(
            events("data: hello\n\n"),
            vec![Event {
                data: "hello".into(),
                ..Event::default()
            }]
        );
    }

    #[test]
    fn accepts_crlf_and_lone_cr_endings() {
        assert_eq!(
            events("data: a\r\n\r\n"),
            vec![Event {
                data: "a".into(),
                ..Event::default()
            }]
        );
        assert_eq!(
            events("data: a\r\r"),
            vec![Event {
                data: "a".into(),
                ..Event::default()
            }]
        );
    }

    #[test]
    fn joins_multiline_data() {
        assert_eq!(
            events("data: one\ndata: two\n\n"),
            vec![Event {
                data: "one\ntwo".into(),
                ..Event::default()
            }]
        );
    }

    #[test]
    fn keeps_named_event_id_and_retry() {
        assert_eq!(
            events("event: done\nid: 7\nretry: 1500\ndata: x\n\n"),
            vec![Event {
                event_type: "done".into(),
                data: "x".into(),
                id: "7".into(),
                retry: 1500,
            }]
        );
    }

    #[test]
    fn ignores_comments_and_unknown_fields() {
        // An unknown field still opens an event (same as the Go builder);
        // a comment line alone does not.
        let parsed = events(": keepalive\n\nfoo: bar\n\ndata: a\n\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].data, "");
        assert_eq!(parsed[1].data, "a");
    }

    #[test]
    fn strips_exactly_one_leading_space() {
        assert_eq!(events("data:  two spaces\n\n")[0].data, " two spaces");
        assert_eq!(events("data:tight\n\n")[0].data, "tight");
    }

    #[test]
    fn flushes_a_truncated_event() {
        assert_eq!(
            events("data: tail"),
            vec![Event {
                data: "tail".into(),
                ..Event::default()
            }]
        );
    }

    #[test]
    fn has_no_line_length_limit() {
        let big = "x".repeat(100_000);
        assert_eq!(events(&format!("data: {big}\n\n"))[0].data.len(), 100_000);
    }

    #[test]
    fn detects_the_done_terminator() {
        assert!(events("data: [DONE]\n\n")[0].is_done());
        assert!(!events("event: x\ndata: [DONE]\n\n")[0].is_done());
    }

    #[test]
    fn writes_events_like_the_go_writer() {
        let event = Event {
            event_type: "message".into(),
            data: "a\r\nb\rc".into(),
            id: "1".into(),
            retry: 0,
        };
        assert_eq!(
            format_event(&event),
            "event: message\ndata: a\ndata: b\ndata: c\nid: 1\n\n"
        );
        assert_eq!(format_event(&Event::default()), "data: \n\n");
        assert_eq!(format_comment("ping"), ": ping\n");
    }
}
