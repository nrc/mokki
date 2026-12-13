use std::{fmt, str::FromStr};

use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeOwned, Error as _, MapAccess, Visitor},
};
use serde_json::{Map, Value};

/// A single event as emitted by `tracing_subscriber::fmt().json()`.
///
/// Every field is optional because the JSON formatter gates each one behind a
/// builder flag (`with_target`, `with_thread_ids`, `with_span_list`, ...).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Event {
    /// Formatted by the subscriber's timer, so the format is not fixed. With
    /// the default timer this is RFC 3339, but e.g. `Uptime` gives `"4.2s"`.
    pub timestamp: Option<String>,

    pub level: Option<Level>,

    /// The event's fields, including `message`. Absent when the formatter was
    /// built with `flatten_event(true)`, in which case the fields are in
    /// [`Event::extra`] instead. Prefer [`Event::fields`].
    pub fields: Option<Map<String, Value>>,

    pub target: Option<String>,

    pub filename: Option<String>,

    pub line_number: Option<u32>,

    /// The innermost span the event was recorded in.
    pub span: Option<Span>,

    /// The full span stack, ordered from root to leaf.
    pub spans: Option<Vec<Span>>,

    pub thread_name: Option<String>,

    /// Rendered with `Debug`, so it looks like `"ThreadId(1)"`.
    pub thread_id: Option<String>,

    /// Any remaining top-level keys. This is where the event's fields end up
    /// under `flatten_event(true)`.
    pub extra: Map<String, Value>,
}

/// Read by hand for a flattened event with a field called what one of the
/// formatter's own keys is, which the line then has twice. The formatter writes
/// the timestamp and the level in front of the fields and everything else
/// after them, so which of the two is the field depends on the key. A derived
/// impl turns the line down for the duplicate.
impl<'de> Deserialize<'de> for Event {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Event, D::Error> {
        struct EventVisitor;

        impl<'de> Visitor<'de> for EventVisitor {
            type Value = Event;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an event")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Event, A::Error> {
                let mut event = Event::default();
                // As they were written, since a field can be of any type.
                let mut after = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "timestamp" if event.timestamp.is_none() => {
                            event.timestamp = map.next_value()?;
                        }
                        "level" if event.level.is_none() => event.level = map.next_value()?,
                        "fields" => event.fields = map.next_value()?,
                        "span" => event.span = map.next_value()?,
                        "spans" => event.spans = map.next_value()?,
                        "target" | "filename" | "line_number" | "threadName" | "threadId" => {
                            if let Some(field) = after.insert(key.clone(), map.next_value()?) {
                                event.extra.insert(key, field);
                            }
                        }
                        _ => {
                            event.extra.insert(key, map.next_value()?);
                        }
                    }
                }
                event.target = take(&mut after, "target")?;
                event.filename = take(&mut after, "filename")?;
                event.line_number = take(&mut after, "line_number")?;
                event.thread_name = take(&mut after, "threadName")?;
                event.thread_id = take(&mut after, "threadId")?;
                Ok(event)
            }
        }

        d.deserialize_map(EventVisitor)
    }
}

/// The value of `key` out of `map`, if it is there.
fn take<T: DeserializeOwned, E: de::Error>(
    map: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<T>, E> {
    let value = map.remove(key).unwrap_or_default();
    serde_json::from_value(value).map_err(E::custom)
}

impl Event {
    /// The event's fields, whether they were nested or flattened into the root.
    pub fn fields(&self) -> &Map<String, Value> {
        self.fields.as_ref().unwrap_or(&self.extra)
    }

    /// The conventional `message` field, if it is present and a string.
    #[cfg(test)]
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
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub name: String,

    /// Set instead of the span's fields if the subscriber failed to render
    /// them as a JSON object.
    pub field_error: Option<String>,

    pub fields: Map<String, Value>,
}

/// Read by hand for a span with a field called `name`. The formatter writes
/// the fields and then the span's own name into the one object, so such a span
/// has the key twice: the last is the span's name, and the one before it is
/// the field. A derived impl turns the line down for the duplicate.
impl<'de> Deserialize<'de> for Span {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Span, D::Error> {
        struct SpanVisitor;

        impl<'de> Visitor<'de> for SpanVisitor {
            type Value = Span;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a span")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Span, A::Error> {
                let mut name = None;
                let mut field_error = None;
                let mut fields = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => {
                            if let Some(field) = name.replace(map.next_value()?) {
                                fields.insert(key, field);
                            }
                        }
                        "field_error" => field_error = map.next_value()?,
                        _ => {
                            fields.insert(key, map.next_value()?);
                        }
                    }
                }
                match name {
                    Some(Value::String(name)) => Ok(Span {
                        name,
                        field_error,
                        fields,
                    }),
                    Some(_) => Err(A::Error::custom("the name of a span is not a string")),
                    None => Err(A::Error::missing_field("name")),
                }
            }
        }

        d.deserialize_map(SpanVisitor)
    }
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

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Level::Trace => write!(f, "trace"),
            Level::Debug => write!(f, "debug"),
            Level::Info => write!(f, "info"),
            Level::Warn => write!(f, "warn"),
            Level::Error => write!(f, "error"),
        }
    }
}

/// The inverse of the `Display` impl above, for reading a level out of what a
/// filter was typed with: `level >= warn` compares levels rather than the text
/// they print as, so the text has to become one. In any case, since the log
/// the user is reading it from has it in capitals.
impl FromStr for Level {
    type Err = String;

    fn from_str(s: &str) -> Result<Level, String> {
        match s.to_ascii_lowercase().as_str() {
            "trace" => Ok(Level::Trace),
            "debug" => Ok(Level::Debug),
            "info" => Ok(Level::Info),
            "warn" => Ok(Level::Warn),
            "error" => Ok(Level::Error),
            _ => Err(format!("no level named `{s}`")),
        }
    }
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
    fn a_flattened_field_called_what_the_formatter_s_key_is_keeps_both() {
        let event: Event = serde_json::from_str(r#"{"timestamp":"2026-12-13T00:09:23.975894Z","level":"INFO","message":"m","level":"high","target":7,"threadName":"mine","target":"demo","threadName":"main"}"#).unwrap();

        assert_eq!(event.level, Some(Level::Info));
        assert_eq!(event.target.as_deref(), Some("demo"));
        assert_eq!(event.thread_name.as_deref(), Some("main"));
        assert_eq!(event.fields()["level"], "high");
        assert_eq!(event.fields()["target"], 7);
        assert_eq!(event.fields()["threadName"], "mine");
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
    }

    #[test]
    fn every_level_reads_back_from_the_name_it_prints() {
        for level in [
            Level::Trace,
            Level::Debug,
            Level::Info,
            Level::Warn,
            Level::Error,
        ] {
            let name = level.to_string();
            assert_eq!(name.parse::<Level>(), Ok(level), "`{name}`");
        }
    }

    #[test]
    fn a_name_which_is_no_level_is_reported_with_the_name() {
        for name in ["warning", "", " warn"] {
            assert!(name.parse::<Level>().is_err(), "`{name}`");
        }
    }

    #[test]
    fn a_level_is_read_from_its_name_in_any_case() {
        for name in ["warn", "WARN", "Warn"] {
            assert_eq!(name.parse(), Ok(Level::Warn), "`{name}`");
        }
    }

    #[test]
    fn malformed_span_fields() {
        let span: Span =
            serde_json::from_str(r#"{"field_error":"expected value","name":"bad"}"#).unwrap();
        assert_eq!(span.name, "bad");
        assert_eq!(span.field_error.as_deref(), Some("expected value"));
        assert!(span.fields.is_empty());
    }

    #[test]
    fn a_span_with_a_field_called_name_keeps_both() {
        // Emitted by tracing-subscriber 0.3 for `info_span!("open", name = "foo")`.
        const LINE: &str = r#"{"timestamp":"2026-12-12T03:16:01.052376Z","level":"INFO","fields":{"message":"opening","size":1},"target":"gen","span":{"name":"foo","name":"open"},"spans":[{"name":"foo","name":"open"}]}"#;
        let event: Event = serde_json::from_str(LINE).unwrap();
        for span in event.span.iter().chain(event.spans.iter().flatten()) {
            assert_eq!(span.name, "open");
            assert_eq!(span.fields["name"], "foo");
        }
    }

    #[test]
    fn a_span_with_no_name_is_not_a_span() {
        for json in ["{}", r#"{"a":1}"#, r#"{"name":1}"#] {
            assert!(serde_json::from_str::<Span>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn event_like_objects() {
        let like = |json: &str| serde_json::from_str::<Event>(json).unwrap().is_event_like();

        // Any one of the marker keys is enough.
        assert!(like(r#"{"level":"INFO"}"#));
        assert!(like(r#"{"timestamp":"2026-08-24T07:04:38.361148Z"}"#));
        assert!(like(r#"{"fields":{}}"#));
        assert!(like(r#"{"target":"demo"}"#));
        assert!(like(NESTED));
        assert!(like(FLATTENED));
        assert!(like(MINIMAL));
    }

    #[test]
    fn other_json_is_not_event_like() {
        let like = |json: &str| serde_json::from_str::<Event>(json).unwrap().is_event_like();

        // Every field is optional, so these all deserialize; only
        // `is_event_like` tells them from a log line.
        assert!(!like("{}"));
        assert!(!like(r#"{"foo":1}"#));
        // A program's own JSON may even share the non-marker keys.
        assert!(!like(r#"{"filename":"data.csv","line_number":3}"#));
        // `flatten_event(true)` puts the message in `extra`, not `fields`, so
        // a bare message is not a marker either.
        assert!(!like(r#"{"message":"hello"}"#));
    }

    #[test]
    fn only_objects_are_events() {
        // Non-objects are not events at all, rather than events that fail
        // `is_event_like`.
        for json in ["[]", "3", r#""text""#, "null", "true"] {
            assert!(serde_json::from_str::<Event>(json).is_err(), "{json}");
        }
    }

    #[test]
    fn fields_without_either_map_is_empty() {
        let event: Event = serde_json::from_str(r#"{"level":"INFO"}"#).unwrap();
        assert!(event.fields().is_empty());
        assert_eq!(event.message(), None);
    }

    #[test]
    fn a_message_that_is_not_a_string_is_not_a_message() {
        let event: Event = serde_json::from_str(r#"{"fields":{"message":42}}"#).unwrap();
        // The field is still there; it just is not the conventional message.
        assert_eq!(event.fields()["message"], 42);
        assert_eq!(event.message(), None);
    }

    #[test]
    fn unknown_levels_are_rejected() {
        assert!(serde_json::from_str::<Level>(r#""FATAL""#).is_err());
        assert!(serde_json::from_str::<Level>(r#""Info""#).is_err());
        // An event carrying one fails to parse rather than losing the level.
        assert!(serde_json::from_str::<Event>(r#"{"level":"FATAL"}"#).is_err());
    }

    #[test]
    fn levels_are_ordered_by_severity() {
        let mut levels = [
            Level::Error,
            Level::Info,
            Level::Trace,
            Level::Warn,
            Level::Debug,
        ];
        levels.sort();
        assert_eq!(
            levels,
            [
                Level::Trace,
                Level::Debug,
                Level::Info,
                Level::Warn,
                Level::Error
            ]
        );
    }

    #[test]
    fn an_empty_span_list_is_kept_as_one() {
        // `with_span_list(true)` outside any span gives `[]`, which is not the
        // same as the flag being off.
        let event: Event = serde_json::from_str(r#"{"level":"INFO","spans":[]}"#).unwrap();
        assert_eq!(event.spans.as_deref(), Some(&[][..]));
        assert_eq!(event.span, None);
    }
}
