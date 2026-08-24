use std::{num::NonZeroUsize, time::Instant};

use crate::json::Level;

pub struct Model {
    events: Vec<Event>,
    spans: Vec<Span>,
    files: Vec<File>,
    // todo files by structure
    by_thread: Vec<(Thread, Vec<EventId>)>,
}

struct EventId(NonZeroUsize);
struct SpanId(NonZeroUsize);
struct FileId(NonZeroUsize);

pub struct Event {
    span: Option<SpanId>,
    pub time: Option<Instant>,
    pub level: Option<Level>,
    pub target: Option<String>,
    file: Option<FileId>,
    pub line_number: Option<u32>,
    pub thread: Option<Thread>,
    pub fields: Result<Vec<(String, Value)>, String>,
}

pub struct File {
    name: String,
    events: Vec<EventId>,
}

pub struct Span {
    pub name: String,
    pub fields: Result<Vec<(String, Value)>, String>,

    first_time: Option<Instant>,
    parent: Option<SpanId>,
    children: Vec<SpanId>,
    events: Vec<EventId>,
}

pub struct Thread {
    id: u64,
    name: Option<String>,
}

pub enum Value {
    Null,
    String(String),
    Int(i64),
    Float(f64),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}
