use serde::Deserialize;
use serde_json::{Map, Value};

/// A single event as emitted by `tracing_subscriber::fmt().json()`.
///
/// Every field is optional because the JSON formatter gates each one behind a
/// builder flag (`with_target`, `with_thread_ids`, `with_span_list`, ...).
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Event {
    /// Formatted by the subscriber's timer, so the format is not fixed. With
    /// the default timer this is RFC 3339, but e.g. `Uptime` gives `"4.2s"`.
    #[serde(default)]
    pub timestamp: Option<String>,

    #[serde(default)]
    pub level: Option<Level>,

    /// The event's fields, including `message`. Absent when the formatter was
    /// built with `flatten_event(true)`, in which case the fields are in
    /// [`Event::extra`] instead. Prefer [`Event::fields`].
    #[serde(default)]
    pub fields: Option<Map<String, Value>>,

    #[serde(default)]
    pub target: Option<String>,

    #[serde(default)]
    pub filename: Option<String>,

    #[serde(default)]
    pub line_number: Option<u32>,

    /// The innermost span the event was recorded in.
    #[serde(default)]
    pub span: Option<Span>,

    /// The full span stack, ordered from root to leaf.
    #[serde(default)]
    pub spans: Option<Vec<Span>>,

    #[serde(default, rename = "threadName")]
    pub thread_name: Option<String>,

    /// Rendered with `Debug`, so it looks like `"ThreadId(1)"`.
    #[serde(default, rename = "threadId")]
    pub thread_id: Option<String>,

    /// Any remaining top-level keys. This is where the event's fields end up
    /// under `flatten_event(true)`.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Event {
    /// The event's fields, whether they were nested or flattened into the root.
    pub fn fields(&self) -> &Map<String, Value> {
        self.fields.as_ref().unwrap_or(&self.extra)
    }

    /// The conventional `message` field, if it is present and a string.
    pub fn message(&self) -> Option<&str> {
        self.fields().get("message")?.as_str()
    }

    /// Whether the object this was parsed from carried at least one key that
    /// marks it as tracing output.
    ///
    /// Every field is optional and unrecognised keys are collected into
    /// [`Event::extra`], so *any* JSON object deserializes as an `Event` --
    /// `{"foo": 1}` included. Use this to tell real log lines from a program's
    /// other JSON output.
    pub fn is_event_like(&self) -> bool {
        self.level.is_some()
            || self.timestamp.is_some()
            || self.fields.is_some()
            || self.target.is_some()
    }
}

/// A span in an event's `span` or `spans` entry: its fields plus its name.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct Span {
    pub name: String,

    /// Set instead of the span's fields if the subscriber failed to render
    /// them as a JSON object.
    #[serde(default)]
    pub field_error: Option<String>,

    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize)]
pub enum Level {
    #[serde(rename = "TRACE", alias = "trace")]
    Trace,
    #[serde(rename = "DEBUG", alias = "debug")]
    Debug,
    #[serde(rename = "INFO", alias = "info")]
    Info,
    #[serde(rename = "WARN", alias = "warn")]
    Warn,
    #[serde(rename = "ERROR", alias = "error")]
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Emitted by tracing-subscriber 0.3 with file, line number, thread ids,
    // thread names, current span and span list all enabled.
    const NESTED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361148Z","level":"WARN","fields":{"message":"in two spans","count":3,"ok":true,"ratio":1.5},"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    // The same event from a formatter built with `flatten_event(true)`.
    const FLATTENED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361297Z","level":"WARN","message":"in two spans","count":3,"ok":true,"ratio":1.5,"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    // Everything the formatter can switch off, switched off.
    const MINIMAL: &str = r#"{"level":"INFO","fields":{"message":"minimal"}}"#;

    #[test]
    fn nested_fields() {
        let event: Event = serde_json::from_str(NESTED).unwrap();

        assert_eq!(event.level, Some(Level::Warn));
        assert_eq!(event.target.as_deref(), Some("demo"));
        assert_eq!(event.filename.as_deref(), Some("src/main.rs"));
        assert_eq!(event.line_number, Some(20));
        assert_eq!(event.thread_name.as_deref(), Some("main"));
        assert_eq!(event.thread_id.as_deref(), Some("ThreadId(1)"));

        assert_eq!(event.message(), Some("in two spans"));
        assert_eq!(event.fields()["count"], 3);
        assert_eq!(event.fields()["ok"], true);
        assert_eq!(event.fields()["ratio"], 1.5);
        assert!(event.extra.is_empty());

        let span = event.span.as_ref().unwrap();
        assert_eq!(span.name, "inner");
        assert_eq!(span.fields["user"], "nrc");
        assert!(!span.fields.contains_key("name"));

        let spans = event.spans.as_ref().unwrap();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].name, "outer");
        assert_eq!(spans[0].fields["req_id"], 7);
        assert_eq!(spans[1].name, "inner");
    }

    #[test]
    fn flattened_fields() {
        let event: Event = serde_json::from_str(FLATTENED).unwrap();

        assert!(event.fields.is_none());
        assert_eq!(event.message(), Some("in two spans"));
        assert_eq!(event.fields()["count"], 3);
        assert_eq!(event.fields()["ratio"], 1.5);

        // Declared keys must not leak into the flattened field map.
        assert_eq!(event.target.as_deref(), Some("demo"));
        assert!(!event.fields().contains_key("target"));
        assert!(!event.fields().contains_key("span"));
    }

    #[test]
    fn minimal_event() {
        let event: Event = serde_json::from_str(MINIMAL).unwrap();

        assert_eq!(event.level, Some(Level::Info));
        assert_eq!(event.message(), Some("minimal"));
        assert_eq!(event.timestamp, None);
        assert_eq!(event.target, None);
        assert_eq!(event.span, None);
        assert_eq!(event.spans, None);
    }

    #[test]
    fn levels() {
        let parse = |s: &str| serde_json::from_str::<Level>(s).unwrap();
        assert_eq!(parse(r#""TRACE""#), Level::Trace);
        assert_eq!(parse(r#""DEBUG""#), Level::Debug);
        assert_eq!(parse(r#""INFO""#), Level::Info);
        assert_eq!(parse(r#""WARN""#), Level::Warn);
        assert_eq!(parse(r#""ERROR""#), Level::Error);
        assert_eq!(parse(r#""info""#), Level::Info);
        assert!(Level::Trace < Level::Error);
    }

    #[test]
    fn malformed_span_fields() {
        let span: Span =
            serde_json::from_str(r#"{"field_error":"expected value","name":"bad"}"#).unwrap();
        assert_eq!(span.name, "bad");
        assert_eq!(span.field_error.as_deref(), Some("expected value"));
        assert!(span.fields.is_empty());
    }
}
