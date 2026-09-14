use core::fmt;
use std::{cmp::Ordering, collections::HashMap, num::NonZeroUsize, str::FromStr};

use jiff::Timestamp;
use serde_json::{Map, Value as JsonValue};

use crate::{
    cmd::{
        args::Symbol,
        predicate::{Atom, Predicate},
    },
    display,
    json::{self, Level},
    session::{Order, State},
};

pub struct Model {
    events: Vec<Event>,
    spans: Vec<Span>,
    files: Vec<File>,
    directories: Vec<Directory>,
    /// The anonymous directory every path hangs off; see [`Directory`].
    root_directory: DirectoryId,
    by_thread: Vec<(Thread, Vec<EventId>)>,
    root_spans: Vec<SpanId>,

    /// Interning tables, keyed as described on the `*_key` functions below.
    span_ids: HashMap<SpanKey, SpanId>,
    file_ids: HashMap<String, FileId>,
    thread_ids: HashMap<String, usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DirectoryId(NonZeroUsize);

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    span: Option<SpanId>,
    pub time: Option<Timestamp>,
    pub level: Option<Level>,
    pub target: Option<String>,
    file: Option<FileId>,
    pub line_number: Option<u32>,
    pub thread: Option<Thread>,
    pub fields: Result<Vec<(String, Value)>, String>,
}

impl Event {
    fn message(&self) -> Option<String> {
        self.fields
            .as_ref()
            .ok()?
            .iter()
            .find(|(f, _)| f == "message")
            .and_then(|(_, v)| Some(v.string()?.to_owned()))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct File {
    /// The path as the formatter emitted it, not just the last component.
    name: String,
    directory: DirectoryId,
    events: Vec<EventId>,
}

/// One component of a source path, holding the paths seen below it.
///
/// `Model::root_directory` is a nameless directory that is not a component of
/// any path: it holds the first component of every path seen, so that a
/// relative path and an absolute one both have somewhere to hang. An absolute
/// path's first component is a directory named `/`.
///
/// Both lists are ordered by name.
#[derive(Debug, Clone, PartialEq)]
pub struct Directory {
    name: String,
    parent: Option<DirectoryId>,
    subdirectories: Vec<DirectoryId>,
    files: Vec<FileId>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub name: String,
    pub fields: Result<Vec<(String, Value)>, String>,

    first_time: Option<Timestamp>,
    parent: Option<SpanId>,
    children: Vec<SpanId>,
    events: Vec<EventId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thread {
    id: Option<u64>,
    name: Option<String>,
}

impl Thread {
    /// Threads sort by id, or by name when the formatter emitted no id. An
    /// unknown id orders before every known one, so the two kinds do not
    /// interleave.
    fn order(&self) -> (Option<u64>, Option<&str>) {
        (self.id, self.name.as_deref())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    String(String),
    Int(i64),
    Float(f64),
    Array(Vec<Value>),
    Object(Vec<(String, Value)>),
}

impl Value {
    fn string(&self) -> Option<&String> {
        match self {
            Value::String(s) => Some(s),
            _ => None,
        }
    }
}

// Ids are one-based so that `Option<Id>` is the same size as `Id`.
macro_rules! id_index {
    ($($ty:ident),*) => {$(
        impl $ty {
            fn from_index(index: usize) -> $ty {
                $ty(NonZeroUsize::new(index + 1).expect("index + 1 is never zero"))
            }

            fn index(self) -> usize {
                self.0.get() - 1
            }
        }
    )*};
}

id_index!(EventId, SpanId, FileId, DirectoryId);

/// A span's identity: its parent, its name, and a digest of its fields.
///
/// tracing's JSON output carries no span ids, only a name and fields repeated
/// on every event recorded within the span, so identity has to be inferred.
/// Two events name the same span exactly when their whole root-to-leaf paths
/// agree; including the parent in the key makes that comparison recursive.
type SpanKey = (Option<SpanId>, String, String);

impl Default for Model {
    fn default() -> Model {
        Model::new()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Column {
    Date,
    Time,
    Message,
    Span,
    Level,
    Target,
}

impl Column {
    /// Every column there is, for the searches which read all of them rather
    /// than the displayed set.
    pub const ALL: [Column; 6] = [
        Column::Date,
        Column::Time,
        Column::Message,
        Column::Span,
        Column::Level,
        Column::Target,
    ];

    fn value(&self, event: &Event, model: &Model) -> Option<ColumnValue> {
        match self {
            Column::Date | Column::Time => event.time.map(ColumnValue::Timestamp),
            Column::Message => event.message().map(ColumnValue::String),
            Column::Span => event
                .span
                .map(|s| ColumnValue::String(model.span(s).name.to_owned())),
            Column::Level => event.level.map(ColumnValue::Level),
            Column::Target => event
                .target
                .as_ref()
                .map(|s| ColumnValue::String(s.to_owned())),
        }
    }

    fn stringify(&self, value: ColumnValue) -> String {
        match self {
            Column::Date => value.timestamp().strftime("%F").to_string(),
            Column::Time => value.timestamp().strftime("%T.%6f").to_string(),
            Column::Level => value.level().to_string(),
            Column::Message | Column::Span | Column::Target => value.string(),
        }
    }
}

impl fmt::Display for Column {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Column::Date => write!(f, "date"),
            Column::Time => write!(f, "time"),
            Column::Message => write!(f, "message"),
            Column::Span => write!(f, "span"),
            Column::Level => write!(f, "level"),
            Column::Target => write!(f, "target"),
        }
    }
}

impl FromStr for Column {
    type Err = String;

    fn from_str(s: &str) -> Result<Column, String> {
        match s {
            "date" => Ok(Column::Date),
            "time" => Ok(Column::Time),
            "message" => Ok(Column::Message),
            "span" => Ok(Column::Span),
            "level" => Ok(Column::Level),
            "target" => Ok(Column::Target),
            _ => Err(format!("no column named `{s}`")),
        }
    }
}

#[derive(PartialEq, PartialOrd)]
enum ColumnValue {
    Timestamp(Timestamp),
    String(String),
    Level(Level),
}

impl ColumnValue {
    fn timestamp(self) -> Timestamp {
        match self {
            ColumnValue::Timestamp(t) => t,
            _ => unreachable!(),
        }
    }

    fn string(self) -> String {
        match self {
            ColumnValue::String(s) => s,
            _ => unreachable!(),
        }
    }

    fn level(self) -> Level {
        match self {
            ColumnValue::Level(l) => l,
            _ => unreachable!(),
        }
    }
}

/// One side of a comparison in a filter: what a column holds for an event, or
/// what a literal says. Not [`Value`], which is what a field holds.
#[derive(Debug, Clone, PartialEq)]
enum Operand {
    Timestamp(Timestamp),
    String(String),
    Level(Level),
    Number(f64),
}

impl From<ColumnValue> for Operand {
    fn from(value: ColumnValue) -> Operand {
        match value {
            ColumnValue::Timestamp(timestamp) => Operand::Timestamp(timestamp),
            ColumnValue::String(string) => Operand::String(string),
            ColumnValue::Level(level) => Operand::Level(level),
        }
    }
}

impl Operand {
    /// How two values compare, or `None` when they do not compare at all.
    ///
    /// A filter is typed as text, so the text is read as whatever it is being
    /// compared with: `level >= warn` and `time > 2026-08-24T07:04:38Z` are
    /// the useful shapes, and both would be false if a string only ever
    /// compared with a string. A number and a string are left apart, so that
    /// quoting a number means something.
    fn compare(&self, other: &Operand) -> Option<Ordering> {
        match (self, other) {
            (Operand::Timestamp(lhs), Operand::Timestamp(rhs)) => lhs.partial_cmp(rhs),
            (Operand::String(lhs), Operand::String(rhs)) => lhs.partial_cmp(rhs),
            (Operand::Level(lhs), Operand::Level(rhs)) => lhs.partial_cmp(rhs),
            (Operand::Number(lhs), Operand::Number(rhs)) => lhs.partial_cmp(rhs),
            (Operand::Level(level), Operand::String(text))
            | (Operand::String(text), Operand::Level(level)) => {
                let read = text.parse::<Level>().ok()?;
                // The text is on whichever side it was typed, so which way
                // round the comparison reads depends on that.
                match self {
                    Operand::Level(_) => level.partial_cmp(&read),
                    _ => read.partial_cmp(level),
                }
            }
            (Operand::Timestamp(timestamp), Operand::String(text))
            | (Operand::String(text), Operand::Timestamp(timestamp)) => {
                let read = parse_timestamp(text)?;
                match self {
                    Operand::Timestamp(_) => timestamp.partial_cmp(&read),
                    _ => read.partial_cmp(timestamp),
                }
            }
            _ => None,
        }
    }
}

impl Model {
    pub fn new() -> Model {
        Model {
            events: Vec::new(),
            spans: Vec::new(),
            files: Vec::new(),
            directories: vec![Directory {
                name: String::new(),
                parent: None,
                subdirectories: Vec::new(),
                files: Vec::new(),
            }],
            root_directory: DirectoryId::from_index(0),
            by_thread: Vec::new(),
            root_spans: Vec::new(),
            span_ids: HashMap::new(),
            file_ids: HashMap::new(),
            thread_ids: HashMap::new(),
        }
    }

    fn span(&self, id: SpanId) -> &Span {
        &self.spans[id.0.get() - 1]
    }

    /// How many events the model holds, for tests in other modules; the ones
    /// here reach into the fields directly.
    #[cfg(test)]
    pub(crate) fn event_count(&self) -> usize {
        self.events.len()
    }

    pub fn render(&self, state: &State) -> display::Data {
        if self.events.is_empty() {
            return display::Data::None;
        }

        // A column which is sorted by carries an arrow saying which way, so
        // that an order set by a column off to the side of the table -- or one
        // which is not in it at all -- can still be read off the screen.
        let headers = state
            .columns
            .iter()
            .map(|c| match state.sort.iter().find(|(sc, _)| sc == c) {
                Some((_, order)) => format!("{c} {}", order.indicator()),
                None => c.to_string(),
            })
            .collect();

        // Sorting reads a column's value, which does not need the column to be
        // on show: the values are computed for the displayed columns followed
        // by any sort column which is not one of them, and the extra ones are
        // dropped again once the rows are in order.
        let mut columns = state.columns.clone();
        let sort: Vec<_> = state
            .sort
            .iter()
            .map(|(c, order)| match columns.iter().position(|cc| cc == c) {
                Some(i) => (i, *order),
                None => {
                    columns.push(*c);
                    (columns.len() - 1, *order)
                }
            })
            .collect();

        let mut events: Vec<_> = self
            .events
            .iter()
            .filter(|e| self.shown(e, state))
            .map(|e| columns.iter().map(|c| c.value(e, self)).collect::<Vec<_>>())
            .collect();
        events.sort_by(|a, b| {
            for &(s, order) in &sort {
                let a = &a[s];
                let b = &b[s];

                // A descending column reverses the whole comparison, missing
                // values included: they sort first one way round and last the
                // other, rather than staying pinned to one end of the table.
                let ordering = match (a, b) {
                    (None, None) => continue,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(a), Some(b)) => {
                        if a == b {
                            continue;
                        } else if a < b {
                            Ordering::Less
                        } else {
                            Ordering::Greater
                        }
                    }
                };

                return match order {
                    Order::Ascending => ordering,
                    Order::Descending => ordering.reverse(),
                };
            }

            Ordering::Equal
        });

        let rows = events
            .into_iter()
            .map(|e| {
                // `zip` stops at the displayed columns, dropping the value of
                // a column which was only computed to sort by.
                e.into_iter()
                    .zip(&state.columns)
                    .map(|(v, c)| v.map(|v| c.stringify(v)).unwrap_or_default())
                    .collect()
            })
            .collect();

        display::Data::Table(display::Table { headers, rows })
    }

    /// Whether an event is drawn.
    ///
    /// The filter and the search term narrow the table for reasons of their
    /// own, so an event has to pass both of them rather than either one.
    fn shown(&self, event: &Event, state: &State) -> bool {
        if let Some(predicate) = &state.filter
            && !self.matches(event, predicate)
        {
            return false;
        }

        match &state.search {
            Some(term) => self.holds_text(event, term),
            None => true,
        }
    }

    /// Whether any column holds `term`, which is what `search` keeps an event
    /// for.
    ///
    /// A column is read as the text it is drawn with, as `>>` reads it, so
    /// `09:00` finds an hour of events. Every column is searched, not only the
    /// displayed ones: which columns are on show is how the table is read, not
    /// what the events are.
    fn holds_text(&self, event: &Event, term: &str) -> bool {
        Column::ALL.iter().any(|column| {
            column
                .value(event, self)
                .is_some_and(|value| column.stringify(value).contains(term))
        })
    }

    /// Whether an event passes a filter.
    ///
    /// A test which cannot be answered is failed rather than errored: an event
    /// with nothing in a column fails every comparison on that column, `!=`
    /// included, and so does a comparison between two kinds of value which do
    /// not compare -- `level > 3`. `!` is how to ask for the events a test
    /// leaves out, since it turns those failures into passes.
    fn matches(&self, event: &Event, predicate: &Predicate) -> bool {
        match predicate {
            // A column on its own asks whether the event has one: `span` is
            // the events inside a span, and `!span` the events outside every
            // span. A literal is always there, so it is always true.
            Predicate::Atom(atom) => match atom {
                Atom::Column(column) => column.value(event, self).is_some(),
                Atom::Number(_) | Atom::String(_) => true,
            },
            Predicate::Not(predicate) => !self.matches(event, predicate),
            Predicate::Binary(lhs, op, rhs) => match (op, &**lhs, &**rhs) {
                (Symbol::And, ..) => self.matches(event, lhs) && self.matches(event, rhs),
                (Symbol::Or, ..) => self.matches(event, lhs) || self.matches(event, rhs),
                // `>>` reads the text a column is shown as, so what is on
                // the screen is what is searched: `time >> 09:00` finds the
                // events of an hour.
                (Symbol::Contains, Predicate::Atom(lhs), Predicate::Atom(rhs)) => {
                    match (self.text(lhs, event), self.text(rhs, event)) {
                        (Some(text), Some(sought)) => text.contains(&sought),
                        _ => false,
                    }
                }
                (symbol, Predicate::Atom(lhs), Predicate::Atom(rhs)) => {
                    let ordering = match (self.value(lhs, event), self.value(rhs, event)) {
                        (Some(lhs), Some(rhs)) => lhs.compare(&rhs),
                        _ => None,
                    };

                    match (symbol, ordering) {
                        (Symbol::EqEq, Some(ordering)) => ordering.is_eq(),
                        (Symbol::NotEq, Some(ordering)) => ordering.is_ne(),
                        (Symbol::Gt, Some(ordering)) => ordering.is_gt(),
                        (Symbol::Lt, Some(ordering)) => ordering.is_lt(),
                        (Symbol::Gte, Some(ordering)) => ordering.is_ge(),
                        (Symbol::Lte, Some(ordering)) => ordering.is_le(),
                        _ => false,
                    }
                }
                // The parser builds a comparison out of two atoms and nothing
                // else, so there is no event this can be asked about.
                _ => false,
            },
        }
    }

    /// What an operand is worth for an event: what the column holds, or what
    /// the literal says.
    fn value(&self, atom: &Atom, event: &Event) -> Option<Operand> {
        match atom {
            Atom::Column(column) => column.value(event, self).map(Operand::from),
            Atom::Number(number) => Some(Operand::Number(*number)),
            Atom::String(string) => Some(Operand::String(string.clone())),
        }
    }

    /// The text an operand reads as, for `>>`. A column reads as the
    /// text it is drawn with, which is not the text it compares as: `time` is
    /// one instant and `09:00:00.000000` is how it looks.
    fn text(&self, atom: &Atom, event: &Event) -> Option<String> {
        match atom {
            Atom::Column(column) => column.value(event, self).map(|v| column.stringify(v)),
            Atom::Number(number) => Some(number.to_string()),
            Atom::String(string) => Some(string.clone()),
        }
    }

    /// Add one deserialized event, interning its spans, source file and thread.
    pub fn push(&mut self, event: &json::Event) -> EventId {
        let id = EventId::from_index(self.events.len());
        let time = event.timestamp.as_deref().and_then(parse_timestamp);

        let span = self.intern_span_path(event, time);
        let file = event.filename.as_deref().map(|name| self.intern_file(name));
        let thread = self.intern_thread(event, id, time);

        self.events.push(Event {
            span,
            time,
            level: event.level,
            target: event.target.clone(),
            file,
            line_number: event.line_number,
            thread,
            fields: Ok(event_fields(event)),
        });

        if let Some(file) = file {
            let at = self.event_position(&self.files[file.index()].events, time);
            self.files[file.index()].events.insert(at, id);
        }
        if let Some(span) = span {
            let at = self.event_position(&self.spans[span.index()].events, time);
            self.spans[span.index()].events.insert(at, id);
        }

        id
    }

    /// Intern every span on the event's stack and return the innermost.
    fn intern_span_path(&mut self, event: &json::Event, time: Option<Timestamp>) -> Option<SpanId> {
        // `spans` is the full stack, root first; `span` is only the innermost.
        // Which of them is present depends on the formatter's `with_span_list`
        // and `with_current_span` flags.
        let path: &[json::Span] = match (&event.spans, &event.span) {
            (Some(spans), _) if !spans.is_empty() => spans,
            (_, Some(span)) => std::slice::from_ref(span),
            _ => return None,
        };

        let mut parent = None;
        for span in path {
            let id = self.intern_span(parent, span);

            // Every span on the path was already open when the event was
            // recorded, so each one started no later than this.
            if let Some(time) = time {
                self.lower_first_time(id, time);
            }

            parent = Some(id);
        }

        parent
    }

    fn intern_span(&mut self, parent: Option<SpanId>, span: &json::Span) -> SpanId {
        let key = (
            parent,
            span.name.clone(),
            field_digest(&span.fields, span.field_error.as_deref()),
        );

        if let Some(&id) = self.span_ids.get(&key) {
            return id;
        }

        let id = SpanId::from_index(self.spans.len());
        self.spans.push(Span {
            name: span.name.clone(),
            fields: match &span.field_error {
                Some(error) => Err(error.clone()),
                None => Ok(fields(&span.fields)),
            },
            first_time: None,
            parent,
            children: Vec::new(),
            events: Vec::new(),
        });

        // `first_time` is still `None` here, so this only puts the span among
        // the other spans whose time is not yet known; `lower_first_time` moves
        // it once the first event that mentions it supplies one.
        match parent {
            Some(parent) => {
                let at = self.span_position(&self.spans[parent.index()].children, None);
                self.spans[parent.index()].children.insert(at, id);
            }
            None => {
                let at = self.span_position(&self.root_spans, None);
                self.root_spans.insert(at, id);
            }
        }
        self.span_ids.insert(key, id);

        id
    }

    fn intern_file(&mut self, name: &str) -> FileId {
        if let Some(&id) = self.file_ids.get(name) {
            return id;
        }

        let (components, _) = split_path(name);
        let mut directory = self.root_directory;
        for component in components {
            directory = self.intern_directory(directory, component);
        }

        let id = FileId::from_index(self.files.len());
        self.files.push(File {
            name: name.to_owned(),
            directory,
            events: Vec::new(),
        });

        // Two files in one directory differ in their last component, so
        // ordering by the whole path orders them by name.
        let at = self.directories[directory.index()]
            .files
            .binary_search_by(|id| self.files[id.index()].name.as_str().cmp(name))
            .expect_err("the file was not interned, so it is not in its directory");
        self.directories[directory.index()].files.insert(at, id);

        self.file_ids.insert(name.to_owned(), id);

        id
    }

    fn intern_directory(&mut self, parent: DirectoryId, name: &str) -> DirectoryId {
        let siblings = &self.directories[parent.index()].subdirectories;
        let at = match siblings
            .binary_search_by(|id| self.directories[id.index()].name.as_str().cmp(name))
        {
            Ok(at) => return siblings[at],
            Err(at) => at,
        };

        let id = DirectoryId::from_index(self.directories.len());
        self.directories.push(Directory {
            name: name.to_owned(),
            parent: Some(parent),
            subdirectories: Vec::new(),
            files: Vec::new(),
        });
        self.directories[parent.index()]
            .subdirectories
            .insert(at, id);

        id
    }

    fn intern_thread(
        &mut self,
        event: &json::Event,
        id: EventId,
        time: Option<Timestamp>,
    ) -> Option<Thread> {
        // Prefer the id, which is unique; fall back to the name, which at least
        // groups events when the formatter emits names but not ids. The prefix
        // keeps a name from colliding with a `ThreadId(..)` string.
        let key = match (&event.thread_id, &event.thread_name) {
            (Some(thread_id), _) => thread_id.clone(),
            (None, Some(name)) => format!("name\u{1}{name}"),
            (None, None) => return None,
        };

        let index = match self.thread_ids.get(&key) {
            Some(&index) => index,
            None => {
                let thread = Thread {
                    id: event.thread_id.as_deref().and_then(parse_thread_id),
                    name: event.thread_name.clone(),
                };

                let index = self
                    .by_thread
                    .partition_point(|(other, _)| other.order() <= thread.order());
                self.by_thread.insert(index, (thread, Vec::new()));

                // `thread_ids` holds positions in `by_thread`, and inserting
                // into the middle has shifted everything after it along.
                for other in self.thread_ids.values_mut() {
                    if *other >= index {
                        *other += 1;
                    }
                }
                self.thread_ids.insert(key, index);
                index
            }
        };

        let at = self.event_position(&self.by_thread[index].1, time);
        self.by_thread[index].1.insert(at, id);

        Some(self.by_thread[index].0.clone())
    }

    /// Move a span's `first_time` earlier, keeping it in order among its
    /// siblings.
    ///
    /// A span is interned the first time an event names it, but its
    /// `first_time` only settles as more events arrive, so the sibling list it
    /// sits in has to be corrected rather than just appended to.
    fn lower_first_time(&mut self, id: SpanId, time: Timestamp) {
        if self.spans[id.index()]
            .first_time
            .is_some_and(|first| first <= time)
        {
            return;
        }
        self.spans[id.index()].first_time = Some(time);

        match self.spans[id.index()].parent {
            Some(parent) => {
                let mut siblings = std::mem::take(&mut self.spans[parent.index()].children);
                self.reposition_span(&mut siblings, id);
                self.spans[parent.index()].children = siblings;
            }
            None => {
                let mut roots = std::mem::take(&mut self.root_spans);
                self.reposition_span(&mut roots, id);
                self.root_spans = roots;
            }
        }
    }

    fn reposition_span(&self, siblings: &mut Vec<SpanId>, id: SpanId) {
        let Some(from) = siblings.iter().position(|&sibling| sibling == id) else {
            return;
        };
        siblings.remove(from);

        let at = self.span_position(siblings, self.spans[id.index()].first_time);
        siblings.insert(at, id);
    }

    /// Where `time` belongs in a list of events ordered by time. Ties keep the
    /// order they arrived in, which for events sharing a timestamp is the order
    /// they were logged in.
    fn event_position(&self, events: &[EventId], time: Option<Timestamp>) -> usize {
        events.partition_point(|id| self.events[id.index()].time <= time)
    }

    /// Where `first_time` belongs in a list of spans ordered by first event.
    fn span_position(&self, spans: &[SpanId], first_time: Option<Timestamp>) -> usize {
        spans.partition_point(|id| self.spans[id.index()].first_time <= first_time)
    }
}

impl Extend<json::Event> for Model {
    fn extend<I: IntoIterator<Item = json::Event>>(&mut self, events: I) {
        for event in events {
            self.push(&event);
        }
    }
}

impl<'a> Extend<&'a json::Event> for Model {
    fn extend<I: IntoIterator<Item = &'a json::Event>>(&mut self, events: I) {
        for event in events {
            self.push(event);
        }
    }
}

impl FromIterator<json::Event> for Model {
    fn from_iter<I: IntoIterator<Item = json::Event>>(events: I) -> Model {
        let mut model = Model::new();
        model.extend(events);
        model
    }
}

impl<'a> FromIterator<&'a json::Event> for Model {
    fn from_iter<I: IntoIterator<Item = &'a json::Event>>(events: I) -> Model {
        let mut model = Model::new();
        model.extend(events);
        model
    }
}

/// An event's fields, whether the formatter nested them under `fields` or
/// flattened them into the root object.
fn event_fields(event: &json::Event) -> Vec<(String, Value)> {
    let mut out = fields(event.fields());

    // `Event::fields` returns whichever of the two is in use. When the nested
    // map is, anything left in `extra` is an unrecognised top-level key rather
    // than a field, but keeping it is better than dropping data on the floor.
    if event.fields.is_some() {
        for (name, value) in &event.extra {
            if !out.iter().any(|(seen, _)| seen == name) {
                out.push((name.clone(), self::value(value)));
            }
        }
    }

    out
}

fn fields(map: &Map<String, JsonValue>) -> Vec<(String, Value)> {
    map.iter()
        .map(|(name, value)| (name.clone(), self::value(value)))
        .collect()
}

fn value(value: &JsonValue) -> Value {
    match value {
        JsonValue::Null => Value::Null,
        // `Value` has no boolean variant.
        JsonValue::Bool(b) => Value::String(b.to_string()),
        JsonValue::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            // A `u64` above `i64::MAX` would lose precision as an `f64`, so
            // keep its digits instead.
            None if n.is_f64() => Value::Float(n.as_f64().expect("checked is_f64")),
            None => Value::String(n.to_string()),
        },
        JsonValue::String(s) => Value::String(s.clone()),
        JsonValue::Array(a) => Value::Array(a.iter().map(self::value).collect()),
        JsonValue::Object(o) => Value::Object(
            o.iter()
                .map(|(name, value)| (name.clone(), self::value(value)))
                .collect(),
        ),
    }
}

/// A string that is equal for two field maps exactly when they hold the same
/// fields. `serde_json::Map` is a `BTreeMap` here, so iteration is by sorted
/// key and the result does not depend on the order the keys were written in.
fn field_digest(map: &Map<String, JsonValue>, field_error: Option<&str>) -> String {
    let mut digest = String::new();

    if let Some(error) = field_error {
        digest.push('\u{1}');
        digest.push_str(error);
    }

    for (name, value) in map {
        digest.push('\u{2}');
        digest.push_str(name);
        digest.push('\u{3}');
        // `Display` for a `serde_json::Value` is compact JSON.
        digest.push_str(&value.to_string());
    }

    digest
}

/// Split a source path into its directory components and its last component.
///
/// Only `/` separates components: `filename` comes from `file!()`, which uses
/// the separator the source was compiled with, and a backslash is a legal
/// character in a path on the platforms this parses paths for.
///
/// An absolute path keeps its root as a component named `/`, so that `/a/b.rs`
/// and `a/b.rs` do not share a directory. Empty components elsewhere -- from a
/// doubled separator -- are dropped.
fn split_path(path: &str) -> (Vec<&str>, &str) {
    let Some((directories, name)) = path.rsplit_once('/') else {
        return (Vec::new(), path);
    };

    let mut components = Vec::new();
    for (i, component) in directories.split('/').enumerate() {
        match component {
            "" if i == 0 => components.push("/"),
            "" => {}
            component => components.push(component),
        }
    }

    (components, name)
}

/// The timestamp format is chosen by the subscriber's timer, and only the
/// default one is a parseable instant -- `Uptime` gives `"4.2s"`, which names
/// no point in time on its own. Anything that is not RFC 3339 is dropped.
fn parse_timestamp(timestamp: &str) -> Option<Timestamp> {
    timestamp.parse::<jiff::Timestamp>().ok()
}

/// `threadId` is the `Debug` rendering of a `std::thread::ThreadId`, so it
/// looks like `"ThreadId(1)"`.
fn parse_thread_id(thread_id: &str) -> Option<u64> {
    let digits = thread_id
        .strip_prefix("ThreadId(")
        .and_then(|rest| rest.strip_suffix(')'))
        .unwrap_or(thread_id);

    digits.trim().parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(json: &str) -> json::Event {
        serde_json::from_str(json).unwrap()
    }

    fn model(lines: &[&str]) -> Model {
        lines.iter().map(|line| event(line)).collect()
    }

    const NESTED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361148Z","level":"WARN","fields":{"message":"in two spans","count":3,"ok":true,"ratio":1.5},"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    const FLATTENED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361297Z","level":"WARN","message":"in two spans","count":3,"ok":true,"ratio":1.5,"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    const MINIMAL: &str = r#"{"level":"INFO","fields":{"message":"minimal"}}"#;

    #[test]
    fn whole_event() {
        let model = model(&[NESTED]);
        assert_eq!(model.events.len(), 1);

        let event = &model.events[0];
        assert_eq!(event.level, Some(Level::Warn));
        assert_eq!(event.target.as_deref(), Some("demo"));
        assert_eq!(event.line_number, Some(20));
        // Seconds and nanoseconds since the epoch, rather than the string
        // parsed again: what is being checked is that the timestamp was read,
        // not that it round-trips.
        assert_eq!(
            event.time,
            Some(Timestamp::new(1787555078, 361_148_000).unwrap())
        );

        assert_eq!(
            event.fields.as_deref().unwrap(),
            [
                ("count".to_owned(), Value::Int(3)),
                (
                    "message".to_owned(),
                    Value::String("in two spans".to_owned())
                ),
                ("ok".to_owned(), Value::String("true".to_owned())),
                ("ratio".to_owned(), Value::Float(1.5)),
            ]
        );

        let file = event.file.unwrap();
        assert_eq!(model.files[file.index()].name, "src/main.rs");
        assert_eq!(model.files[file.index()].events, [EventId::from_index(0)]);

        assert_eq!(
            event.thread,
            Some(Thread {
                id: Some(1),
                name: Some("main".to_owned())
            })
        );
        assert_eq!(model.by_thread.len(), 1);
        assert_eq!(model.by_thread[0].1, [EventId::from_index(0)]);
    }

    #[test]
    fn span_path_becomes_a_tree() {
        let model = model(&[NESTED]);
        assert_eq!(model.spans.len(), 2);

        let outer = &model.spans[0];
        assert_eq!(outer.name, "outer");
        assert_eq!(outer.parent, None);
        assert_eq!(outer.children, [SpanId::from_index(1)]);
        // Events hang off the span they were recorded in, not its ancestors.
        assert!(outer.events.is_empty());
        assert_eq!(
            outer.fields.as_deref().unwrap(),
            [
                ("kind".to_owned(), Value::String("http".to_owned())),
                ("req_id".to_owned(), Value::Int(7)),
            ]
        );

        let inner = &model.spans[1];
        assert_eq!(inner.name, "inner");
        assert_eq!(inner.parent, Some(SpanId::from_index(0)));
        assert_eq!(inner.events, [EventId::from_index(0)]);

        assert_eq!(model.events[0].span, Some(SpanId::from_index(1)));
        assert_eq!(model.root_spans, [SpanId::from_index(0)]);
    }

    #[test]
    fn root_spans() {
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"name":"a"},{"name":"a1"}]}"#,
            // Same root, so it must not be listed twice.
            r#"{"level":"INFO","fields":{},"spans":[{"name":"a"},{"name":"a2"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"b"}]}"#,
            // A span named like a root, but nested -- not a root.
            r#"{"level":"INFO","fields":{},"spans":[{"name":"b"},{"name":"a"}]}"#,
        ]);

        let names: Vec<_> = model
            .root_spans
            .iter()
            .map(|id| model.spans[id.index()].name.as_str())
            .collect();
        assert_eq!(names, ["a", "b"]);
        assert!(
            model
                .root_spans
                .iter()
                .all(|id| model.spans[id.index()].parent.is_none())
        );
    }

    #[test]
    fn identical_paths_are_one_span() {
        let model = model(&[NESTED, FLATTENED]);

        assert_eq!(model.events.len(), 2);
        assert_eq!(model.spans.len(), 2);
        assert_eq!(model.events[0].span, model.events[1].span);
        assert_eq!(
            model.spans[1].events,
            [EventId::from_index(0), EventId::from_index(1)]
        );
        // The source file and thread are interned too.
        assert_eq!(model.files.len(), 1);
        assert_eq!(model.by_thread.len(), 1);
    }

    #[test]
    fn differing_fields_are_different_spans() {
        let a = r#"{"level":"INFO","fields":{},"spans":[{"req_id":1,"name":"outer"},{"name":"inner"}]}"#;
        let b = r#"{"level":"INFO","fields":{},"spans":[{"req_id":2,"name":"outer"},{"name":"inner"}]}"#;
        let model = model(&[a, b]);

        // The two `inner` spans differ only in their parent, and must still be
        // told apart -- that is what makes the key recursive.
        assert_eq!(model.spans.len(), 4);
        assert_ne!(model.events[0].span, model.events[1].span);
        assert_eq!(model.spans[1].name, "inner");
        assert_eq!(model.spans[3].name, "inner");
        assert_eq!(model.spans[1].parent, Some(SpanId::from_index(0)));
        assert_eq!(model.spans[3].parent, Some(SpanId::from_index(2)));
    }

    #[test]
    fn field_order_does_not_split_a_span() {
        let a = r#"{"level":"INFO","fields":{},"spans":[{"a":1,"b":2,"name":"s"}]}"#;
        let b = r#"{"level":"INFO","fields":{},"spans":[{"b":2,"a":1,"name":"s"}]}"#;
        let model = model(&[a, b]);

        assert_eq!(model.spans.len(), 1);
    }

    #[test]
    fn span_list_and_current_span_agree() {
        // `with_span_list(false)` leaves only the innermost span, which has to
        // interoperate with the same span seen as a one-element list.
        let list = r#"{"level":"INFO","fields":{},"spans":[{"user":"nrc","name":"only"}]}"#;
        let current = r#"{"level":"INFO","fields":{},"span":{"user":"nrc","name":"only"}}"#;
        let model = model(&[list, current]);

        assert_eq!(model.spans.len(), 1);
        assert_eq!(model.events[0].span, model.events[1].span);
    }

    #[test]
    fn first_time_is_the_earliest_on_the_path() {
        let at = |t: &str| {
            format!(
                r#"{{"timestamp":"{t}","level":"INFO","fields":{{}},"spans":[{{"name":"outer"}},{{"name":"inner"}}]}}"#
            )
        };
        // Out of order, so the later event must not overwrite the earlier one.
        let model = model(&[
            &at("2026-08-24T07:04:39Z"),
            &at("2026-08-24T07:04:38Z"),
            &at("2026-08-24T07:04:40Z"),
        ]);

        let expected = Some(Timestamp::from_second(1787555078).unwrap());
        assert_eq!(model.spans[0].first_time, expected);
        assert_eq!(model.spans[1].first_time, expected);
    }

    #[test]
    fn flattened_fields_are_found() {
        let model = model(&[FLATTENED]);
        let fields = model.events[0].fields.as_deref().unwrap();

        assert!(fields.contains(&(
            "message".to_owned(),
            Value::String("in two spans".to_owned())
        )));
        assert!(fields.contains(&("count".to_owned(), Value::Int(3))));
        // Declared keys are not fields.
        assert!(!fields.iter().any(|(name, _)| name == "target"));
        assert!(!fields.iter().any(|(name, _)| name == "spans"));
    }

    #[test]
    fn unrecognised_top_level_keys_are_kept_as_fields() {
        let model = model(&[r#"{"level":"INFO","fields":{"message":"hi"},"nonstandard":1}"#]);

        assert_eq!(
            model.events[0].fields.as_deref().unwrap(),
            [
                ("message".to_owned(), Value::String("hi".to_owned())),
                ("nonstandard".to_owned(), Value::Int(1)),
            ]
        );
    }

    #[test]
    fn minimal_event() {
        let model = model(&[MINIMAL]);
        let event = &model.events[0];

        assert_eq!(event.span, None);
        assert_eq!(event.file, None);
        assert_eq!(event.thread, None);
        assert_eq!(event.time, None);
        assert!(model.spans.is_empty());
        assert!(model.root_spans.is_empty());
        assert!(model.files.is_empty());
        assert!(model.by_thread.is_empty());
    }

    #[test]
    fn span_field_error_becomes_err() {
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"field_error":"boom","name":"bad"}]}"#,
        ]);

        assert_eq!(model.spans[0].name, "bad");
        assert_eq!(model.spans[0].fields, Err("boom".to_owned()));
    }

    #[test]
    fn values() {
        let model = model(&[
            r#"{"level":"INFO","fields":{"n":null,"t":true,"f":false,"i":-7,"big":18446744073709551615,"x":0.5,"a":[1,"two"],"o":{"k":[]}}}"#,
        ]);

        let fields: HashMap<_, _> = model.events[0]
            .fields
            .clone()
            .unwrap()
            .into_iter()
            .collect();

        assert_eq!(fields["n"], Value::Null);
        // Booleans have no variant of their own, so they render as text.
        assert_eq!(fields["t"], Value::String("true".to_owned()));
        assert_eq!(fields["f"], Value::String("false".to_owned()));
        assert_eq!(fields["i"], Value::Int(-7));
        // Too big for an `i64`, and an `f64` would lose the low bits.
        assert_eq!(
            fields["big"],
            Value::String("18446744073709551615".to_owned())
        );
        assert_eq!(fields["x"], Value::Float(0.5));
        assert_eq!(
            fields["a"],
            Value::Array(vec![Value::Int(1), Value::String("two".to_owned())])
        );
        assert_eq!(
            fields["o"],
            Value::Object(vec![("k".to_owned(), Value::Array(Vec::new()))])
        );
    }

    #[test]
    fn threads() {
        let one = r#"{"level":"INFO","fields":{},"threadName":"main","threadId":"ThreadId(1)"}"#;
        let two = r#"{"level":"INFO","fields":{},"threadName":"worker","threadId":"ThreadId(2)"}"#;
        let model = model(&[one, two, one]);

        assert_eq!(model.by_thread.len(), 2);
        assert_eq!(model.by_thread[0].0.id, Some(1));
        assert_eq!(
            model.by_thread[0].1,
            [EventId::from_index(0), EventId::from_index(2)]
        );
        assert_eq!(model.by_thread[1].0.name.as_deref(), Some("worker"));
        assert_eq!(model.by_thread[1].1, [EventId::from_index(1)]);
    }

    #[test]
    fn thread_without_an_id_groups_by_name() {
        let model = model(&[
            r#"{"level":"INFO","fields":{},"threadName":"worker"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"worker"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 1);
        assert_eq!(model.by_thread[0].0.id, None);
        assert_eq!(model.by_thread[0].1.len(), 2);
    }

    #[test]
    fn unparseable_thread_id() {
        let model = model(&[r#"{"level":"INFO","fields":{},"threadId":"tokio-runtime-worker"}"#]);

        assert_eq!(
            model.events[0].thread,
            Some(Thread {
                id: None,
                name: None
            })
        );
    }

    #[test]
    fn timestamps() {
        let parse = |t: &str| {
            model(&[&format!(
                r#"{{"timestamp":"{t}","level":"INFO","fields":{{}}}}"#
            )])
            .events[0]
                .time
        };

        assert_eq!(
            parse("1970-01-01T00:00:01.5Z"),
            Some(Timestamp::new(1, 500_000_000).unwrap())
        );
        // A non-`Z` offset still names an instant.
        assert_eq!(
            parse("1970-01-01T01:00:00+01:00"),
            Some(Timestamp::UNIX_EPOCH)
        );
        // `Uptime` and `SystemTime` timers do not.
        assert_eq!(parse("4.2s"), None);
        assert_eq!(parse("Aug 24 07:04:38.361"), None);
    }

    /// The time of each event in `ids`, in list order.
    fn times(model: &Model, ids: &[EventId]) -> Vec<Option<Timestamp>> {
        ids.iter().map(|id| model.events[id.index()].time).collect()
    }

    fn at(time: &str) -> Option<Timestamp> {
        parse_timestamp(time)
    }

    #[test]
    fn events_are_ordered_by_time() {
        // Same span, same source file and same thread, logged out of order.
        let logged = |time: &str| {
            format!(
                r#"{{"timestamp":"{time}","level":"INFO","fields":{{}},"filename":"a.rs","spans":[{{"name":"s"}}],"threadId":"ThreadId(1)"}}"#
            )
        };
        let model = model(&[
            &logged("2026-08-24T07:00:03Z"),
            &logged("2026-08-24T07:00:01Z"),
            &logged("2026-08-24T07:00:04Z"),
            &logged("2026-08-24T07:00:02Z"),
        ]);

        let expected = [
            at("2026-08-24T07:00:01Z"),
            at("2026-08-24T07:00:02Z"),
            at("2026-08-24T07:00:03Z"),
            at("2026-08-24T07:00:04Z"),
        ];
        assert_eq!(times(&model, &model.spans[0].events), expected);
        assert_eq!(times(&model, &model.files[0].events), expected);
        assert_eq!(times(&model, &model.by_thread[0].1), expected);

        // Ordering the id lists must not disturb the arena the ids point into.
        assert_eq!(
            model.events[0].time,
            at("2026-08-24T07:00:03Z"),
            "events are stored in arrival order"
        );
    }

    #[test]
    fn events_sharing_a_time_keep_arrival_order() {
        let logged = |message: &str| {
            format!(
                r#"{{"timestamp":"2026-08-24T07:00:00Z","level":"INFO","fields":{{"message":"{message}"}},"spans":[{{"name":"s"}}]}}"#
            )
        };
        let model = model(&[&logged("first"), &logged("second"), &logged("third")]);

        assert_eq!(
            model.spans[0].events,
            [
                EventId::from_index(0),
                EventId::from_index(1),
                EventId::from_index(2)
            ]
        );
    }

    #[test]
    fn events_without_a_time_sort_first() {
        let model = model(&[
            r#"{"timestamp":"2026-08-24T07:00:00Z","level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
        ]);

        assert_eq!(
            times(&model, &model.spans[0].events),
            [None, at("2026-08-24T07:00:00Z")]
        );
    }

    #[test]
    fn root_spans_are_ordered_by_first_time() {
        let logged = |time: &str, span: &str| {
            format!(
                r#"{{"timestamp":"{time}","level":"INFO","fields":{{}},"spans":[{{"name":"{span}"}}]}}"#
            )
        };
        // `late` is interned first but starts later, so it has to move once
        // `early` shows up.
        let model = model(&[
            &logged("2026-08-24T07:00:09Z", "late"),
            &logged("2026-08-24T07:00:05Z", "early"),
            &logged("2026-08-24T07:00:07Z", "middle"),
        ]);

        let names: Vec<_> = model
            .root_spans
            .iter()
            .map(|id| model.spans[id.index()].name.as_str())
            .collect();
        assert_eq!(names, ["early", "middle", "late"]);
    }

    #[test]
    fn children_reorder_when_a_span_turns_out_to_be_earlier() {
        let logged = |time: &str, child: &str| {
            format!(
                r#"{{"timestamp":"{time}","level":"INFO","fields":{{}},"spans":[{{"name":"root"}},{{"name":"{child}"}}]}}"#
            )
        };
        let model = model(&[
            &logged("2026-08-24T07:00:09Z", "b"),
            &logged("2026-08-24T07:00:05Z", "a"),
            // An out-of-order event drags `b` ahead of `a` after the fact.
            &logged("2026-08-24T07:00:01Z", "b"),
        ]);

        let root = &model.spans[0];
        let names: Vec<_> = root
            .children
            .iter()
            .map(|id| model.spans[id.index()].name.as_str())
            .collect();
        assert_eq!(names, ["b", "a"]);
        assert_eq!(root.first_time, at("2026-08-24T07:00:01Z"));
        assert_eq!(model.root_spans, [SpanId::from_index(0)]);
    }

    #[test]
    fn threads_are_ordered_by_id() {
        let logged =
            |id: u64| format!(r#"{{"level":"INFO","fields":{{}},"threadId":"ThreadId({id})"}}"#);
        let model = model(&[&logged(3), &logged(1), &logged(10), &logged(2)]);

        let ids: Vec<_> = model.by_thread.iter().map(|(t, _)| t.id).collect();
        assert_eq!(ids, [Some(1), Some(2), Some(3), Some(10)]);
    }

    #[test]
    fn threads_without_an_id_are_ordered_by_name() {
        let named =
            |name: &str| format!(r#"{{"level":"INFO","fields":{{}},"threadName":"{name}"}}"#);
        let model = model(&[
            &named("worker"),
            &named("main"),
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(7)","threadName":"zzz"}"#,
        ]);

        let order: Vec<_> = model
            .by_thread
            .iter()
            .map(|(t, _)| (t.id, t.name.as_deref()))
            .collect();
        // Unknown ids come before known ones rather than interleaving by name.
        assert_eq!(
            order,
            [
                (None, Some("main")),
                (None, Some("worker")),
                (Some(7), Some("zzz")),
            ]
        );
    }

    #[test]
    fn thread_events_survive_reordering_of_by_thread() {
        // Interning thread 1 second shifts thread 3's row along, so the
        // `thread_ids` lookup has to be fixed up or the next event on thread 3
        // lands in the wrong row.
        let logged = |id: u64, message: &str| {
            format!(
                r#"{{"level":"INFO","fields":{{"message":"{message}"}},"threadId":"ThreadId({id})"}}"#
            )
        };
        let model = model(&[
            &logged(3, "a"),
            &logged(1, "b"),
            &logged(3, "c"),
            &logged(2, "d"),
            &logged(3, "e"),
        ]);

        let rows: Vec<_> = model
            .by_thread
            .iter()
            .map(|(thread, events)| (thread.id, events.clone()))
            .collect();
        assert_eq!(
            rows,
            [
                (Some(1), vec![EventId::from_index(1)]),
                (Some(2), vec![EventId::from_index(3)]),
                (
                    Some(3),
                    vec![
                        EventId::from_index(0),
                        EventId::from_index(2),
                        EventId::from_index(4)
                    ]
                ),
            ]
        );
    }

    /// Render the directory tree as indented lines, directories then files.
    fn tree(model: &Model) -> Vec<String> {
        fn walk(model: &Model, id: DirectoryId, depth: usize, out: &mut Vec<String>) {
            let directory = &model.directories[id.index()];

            for &file in &directory.files {
                out.push(format!(
                    "{:indent$}{}",
                    "",
                    model.files[file.index()].name,
                    indent = depth * 2
                ));
            }
            for &child in &directory.subdirectories {
                out.push(format!(
                    "{:indent$}{}/",
                    "",
                    // The root component is already named `/`.
                    model.directories[child.index()].name.trim_end_matches('/'),
                    indent = depth * 2
                ));
                walk(model, child, depth + 1, out);
            }
        }

        let mut out = Vec::new();
        walk(model, model.root_directory, 0, &mut out);
        out
    }

    fn in_file(name: &str) -> String {
        format!(r#"{{"level":"INFO","fields":{{}},"filename":"{name}"}}"#)
    }

    #[test]
    fn empty_model_has_only_the_root_directory() {
        let model = Model::new();

        assert_eq!(model.directories.len(), 1);
        assert_eq!(model.root_directory, DirectoryId::from_index(0));
        assert_eq!(model.directories[0].parent, None);
        assert!(tree(&model).is_empty());
    }

    #[test]
    fn files_build_a_tree() {
        let model = model(&[
            &in_file("src/input/file.rs"),
            &in_file("src/main.rs"),
            &in_file("src/input/command.rs"),
            &in_file("build.rs"),
        ]);

        assert_eq!(
            tree(&model),
            [
                // A file with no directory hangs off the root.
                "build.rs",
                "src/",
                "  src/main.rs",
                "  input/",
                "    src/input/command.rs",
                "    src/input/file.rs",
            ]
        );
    }

    #[test]
    fn shared_directories_are_interned() {
        let model = model(&[&in_file("a/b/one.rs"), &in_file("a/b/two.rs")]);

        // root, `a`, `a/b` -- and nothing duplicated.
        assert_eq!(model.directories.len(), 3);
        assert_eq!(model.files.len(), 2);
        assert_eq!(
            model.files[0].directory, model.files[1].directory,
            "both files are in a/b"
        );

        let b = model.files[0].directory;
        assert_eq!(model.directories[b.index()].name, "b");
        assert_eq!(
            model.directories[b.index()].parent,
            Some(DirectoryId::from_index(1))
        );
        assert_eq!(model.directories[1].name, "a");
        assert_eq!(
            model.directories[1].parent,
            Some(model.root_directory),
            "the first component hangs off the root"
        );
    }

    #[test]
    fn repeated_events_do_not_grow_the_tree() {
        let model = model(&[&in_file("src/main.rs"), &in_file("src/main.rs")]);

        assert_eq!(model.files.len(), 1);
        assert_eq!(model.directories.len(), 2);
        assert_eq!(model.directories[1].files.len(), 1);
        assert_eq!(model.files[0].events.len(), 2);
    }

    #[test]
    fn absolute_paths_keep_their_root() {
        let model = model(&[&in_file("/a/one.rs"), &in_file("a/two.rs")]);

        // The two `a`s are different directories.
        assert_eq!(
            tree(&model),
            ["/", "  a/", "    /a/one.rs", "a/", "  a/two.rs"]
        );
        assert_ne!(model.files[0].directory, model.files[1].directory);
    }

    #[test]
    fn directories_and_files_are_ordered_by_name() {
        let model = model(&[
            &in_file("z/z.rs"),
            &in_file("m/b.rs"),
            &in_file("a/q.rs"),
            &in_file("m/a.rs"),
        ]);

        assert_eq!(
            tree(&model),
            [
                "a/", "  a/q.rs", "m/", "  m/a.rs", "  m/b.rs", "z/", "  z/z.rs",
            ]
        );
    }

    #[test]
    fn split_paths() {
        assert_eq!(split_path("main.rs"), (Vec::new(), "main.rs"));
        assert_eq!(split_path("src/main.rs"), (vec!["src"], "main.rs"));
        assert_eq!(split_path("/src/main.rs"), (vec!["/", "src"], "main.rs"));
        assert_eq!(split_path("/main.rs"), (vec!["/"], "main.rs"));
        // A doubled separator adds no component.
        assert_eq!(split_path("a//b/c.rs"), (vec!["a", "b"], "c.rs"));
        // A trailing separator leaves an empty last component, as `file!()`
        // never emits one.
        assert_eq!(split_path("a/b/"), (vec!["a", "b"], ""));
        assert_eq!(
            split_path("a\\b.rs"),
            (Vec::new(), "a\\b.rs"),
            "a backslash is an ordinary character"
        );
    }

    #[test]
    fn push_returns_ids_in_arrival_order() {
        let mut model = Model::new();
        assert_eq!(model.push(&event(MINIMAL)), EventId::from_index(0));
        assert_eq!(model.push(&event(NESTED)), EventId::from_index(1));
        assert_eq!(model.events.len(), 2);
    }

    #[test]
    fn a_new_model_is_empty() {
        let model = Model::default();

        assert!(model.events.is_empty());
        assert!(model.spans.is_empty());
        assert!(model.files.is_empty());
        assert!(model.by_thread.is_empty());
        assert!(model.root_spans.is_empty());
        // Only the root, which is not a component of any path.
        assert_eq!(model.directories.len(), 1);
    }

    #[test]
    fn extending_adds_to_what_is_already_there() {
        // Events arrive a batch at a time as the inputs are refreshed, so a
        // second batch must extend the first rather than start afresh.
        let mut model = Model::new();
        model.extend([event(NESTED)]);
        model.extend([event(FLATTENED)]);

        assert_eq!(model.events.len(), 2);
        // The second batch's spans were interned against the first batch's.
        assert_eq!(model.spans.len(), 2);
        assert_eq!(model.events[0].span, model.events[1].span);
    }

    #[test]
    fn extending_by_reference_matches_extending_by_value() {
        let owned: Model = vec![event(NESTED), event(MINIMAL)].into_iter().collect();
        let borrowed: Model = [event(NESTED), event(MINIMAL)].iter().collect();

        assert_eq!(owned.events, borrowed.events);
        assert_eq!(owned.spans, borrowed.spans);
        assert_eq!(owned.files, borrowed.files);

        let mut by_ref = Model::new();
        by_ref.extend(&[event(NESTED), event(MINIMAL)]);
        assert_eq!(by_ref.events, owned.events);
    }

    #[test]
    fn an_empty_span_list_falls_back_to_the_current_span() {
        // `with_span_list(true)` emits `[]` for an event outside any span, so
        // an empty list must not shadow the `span` key next to it.
        let model = model(&[r#"{"level":"INFO","fields":{},"spans":[],"span":{"name":"only"}}"#]);

        assert_eq!(model.spans.len(), 1);
        assert_eq!(model.spans[0].name, "only");
        assert_eq!(model.events[0].span, Some(SpanId::from_index(0)));
    }

    #[test]
    fn an_empty_span_list_alone_leaves_the_event_unparented() {
        let model = model(&[r#"{"level":"INFO","fields":{},"spans":[]}"#]);

        assert_eq!(model.events[0].span, None);
        assert!(model.spans.is_empty());
        assert!(model.root_spans.is_empty());
    }

    #[test]
    fn the_span_list_wins_over_the_current_span() {
        // Both are emitted when both flags are on. The list is the whole
        // stack, so it says strictly more than the innermost span alone.
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"name":"outer"},{"name":"inner"}],"span":{"name":"inner"}}"#,
        ]);

        assert_eq!(model.spans.len(), 2);
        let inner = model.events[0].span.unwrap();
        assert_eq!(model.spans[inner.index()].name, "inner");
        assert_eq!(
            model.spans[inner.index()].parent,
            Some(SpanId::from_index(0)),
            "the event's span keeps the parent the list gave it"
        );
    }

    #[test]
    fn a_recursive_span_is_one_span_per_depth() {
        let model = model(&[r#"{"level":"INFO","fields":{},"spans":[{"name":"f"},{"name":"f"}]}"#]);

        // Same name and fields, but different depths, so not the same span.
        assert_eq!(model.spans.len(), 2);
        assert_eq!(model.spans[1].parent, Some(SpanId::from_index(0)));
        assert_eq!(model.root_spans, [SpanId::from_index(0)]);
    }

    #[test]
    fn a_field_error_tells_spans_apart() {
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"field_error":"boom","name":"s"}]}"#,
            // The same failure again is the same span as the second.
            r#"{"level":"INFO","fields":{},"spans":[{"field_error":"boom","name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"field_error":"other","name":"s"}]}"#,
        ]);

        assert_eq!(model.spans.len(), 3);
        assert_eq!(model.spans[0].fields, Ok(Vec::new()));
        assert_eq!(model.spans[1].fields, Err("boom".to_owned()));
        assert_eq!(model.spans[2].fields, Err("other".to_owned()));
        assert_eq!(model.spans[1].events.len(), 2);
    }

    #[test]
    fn similar_field_maps_are_not_the_same_span() {
        // The digest separates names from values, so these must not collide
        // however the pieces are concatenated.
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"ab":1,"name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"a":"b1","name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"a":1,"b":2,"name":"s"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"a":"1b2","name":"s"}]}"#,
        ]);

        assert_eq!(model.spans.len(), 4);
    }

    #[test]
    fn a_field_and_a_top_level_key_of_the_same_name_do_not_both_appear() {
        // `fields` is in use, so the top-level `message` is an unrecognised
        // key rather than the event's message; the real field keeps the name.
        let model = model(&[r#"{"level":"INFO","fields":{"message":"real"},"message":"stray"}"#]);

        assert_eq!(
            model.events[0].fields.as_deref().unwrap(),
            [("message".to_owned(), Value::String("real".to_owned()))]
        );
    }

    #[test]
    fn thread_ids() {
        assert_eq!(parse_thread_id("ThreadId(1)"), Some(1));
        // A bare number, in case the formatter ever writes one.
        assert_eq!(parse_thread_id("7"), Some(7));
        assert_eq!(parse_thread_id("ThreadId( 7 )"), Some(7));
        assert_eq!(parse_thread_id("ThreadId(-1)"), None);
        assert_eq!(parse_thread_id("ThreadId()"), None);
        assert_eq!(parse_thread_id("ThreadId(1"), None);
        assert_eq!(parse_thread_id(""), None);
        assert_eq!(parse_thread_id("tokio-runtime-worker"), None);
    }

    #[test]
    fn a_thread_is_identified_by_its_id_not_its_name() {
        // The name is whatever the first event on the thread carried, since
        // the id is what makes two events the same thread. A later rename does
        // not split the thread in two.
        let model = model(&[
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(1)","threadName":"first"}"#,
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(1)","threadName":"second"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 1);
        assert_eq!(model.by_thread[0].0.name.as_deref(), Some("first"));
        assert_eq!(model.by_thread[0].1.len(), 2);
    }

    #[test]
    fn a_named_thread_and_an_identified_one_are_not_merged() {
        // Without an id there is nothing to match the named thread to, so the
        // two are kept apart rather than guessed at.
        let model = model(&[
            r#"{"level":"INFO","fields":{},"threadName":"main"}"#,
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(1)","threadName":"main"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 2);
        assert_eq!(model.by_thread[0].0.id, None);
        assert_eq!(model.by_thread[1].0.id, Some(1));
    }

    #[test]
    fn a_thread_name_cannot_be_mistaken_for_an_id() {
        // The name key is prefixed, so a thread named `ThreadId(1)` is not the
        // thread whose id is 1.
        let model = model(&[
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(1)"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"ThreadId(1)"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 2);
    }

    #[test]
    fn events_with_no_thread_are_not_grouped_together() {
        let model = model(&[MINIMAL, MINIMAL]);

        assert!(model.by_thread.is_empty());
        assert!(model.events.iter().all(|e| e.thread.is_none()));
    }

    #[test]
    fn a_file_is_interned_by_its_whole_path() {
        // The same basename in two directories is two files.
        let model = model(&[&in_file("a/mod.rs"), &in_file("b/mod.rs")]);

        assert_eq!(model.files.len(), 2);
        assert_ne!(model.files[0].directory, model.files[1].directory);
        assert_eq!(model.files[0].name, "a/mod.rs");
    }

    #[test]
    fn a_path_that_is_only_a_directory() {
        // `file!()` never emits one, but a trailing separator must not panic
        // or lose the directories leading up to it.
        let model = model(&[&in_file("a/b/")]);

        assert_eq!(model.files.len(), 1);
        assert_eq!(model.files[0].name, "a/b/");
        assert_eq!(tree(&model), ["a/", "  b/", "    a/b/"]);
    }

    #[test]
    fn split_degenerate_paths() {
        assert_eq!(split_path(""), (Vec::new(), ""));
        assert_eq!(split_path("/"), (vec!["/"], ""));
        assert_eq!(split_path("//"), (vec!["/"], ""));
        assert_eq!(split_path("a/"), (vec!["a"], ""));
    }

    #[test]
    fn the_root_directory_is_not_a_path_component() {
        let model = model(&[&in_file("main.rs")]);

        // A file with no directory of its own hangs off the root, and the root
        // stays nameless and parentless.
        assert_eq!(model.files[0].directory, model.root_directory);
        assert_eq!(model.directories.len(), 1);
        assert!(model.directories[0].name.is_empty());
        assert_eq!(model.directories[0].parent, None);
    }

    #[test]
    fn file_events_are_ordered_across_refreshes() {
        // Events for one file can arrive from several batches, out of order.
        let logged = |time: &str| {
            format!(r#"{{"timestamp":"{time}","level":"INFO","fields":{{}},"filename":"a.rs"}}"#)
        };
        let mut model = Model::new();
        model.extend([event(&logged("2026-08-24T07:00:03Z"))]);
        model.extend([event(&logged("2026-08-24T07:00:01Z"))]);

        assert_eq!(
            times(&model, &model.files[0].events),
            [at("2026-08-24T07:00:01Z"), at("2026-08-24T07:00:03Z")]
        );
    }

    #[test]
    fn a_span_keeps_its_first_time_when_a_later_event_arrives() {
        let logged = |time: &str| {
            format!(
                r#"{{"timestamp":"{time}","level":"INFO","fields":{{}},"spans":[{{"name":"s"}}]}}"#
            )
        };
        let model = model(&[
            &logged("2026-08-24T07:00:01Z"),
            &logged("2026-08-24T07:00:09Z"),
        ]);

        assert_eq!(model.spans[0].first_time, at("2026-08-24T07:00:01Z"));
        assert_eq!(model.root_spans, [SpanId::from_index(0)]);
    }

    #[test]
    fn a_span_seen_only_without_a_time_keeps_none() {
        let model = model(&[
            r#"{"level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
            r#"{"timestamp":"4.2s","level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
        ]);

        // An unparseable timestamp is no timestamp, so nothing to order by.
        assert_eq!(model.spans[0].first_time, None);
        assert_eq!(model.spans[0].events.len(), 2);
    }

    #[test]
    fn an_event_field_map_may_be_empty() {
        let model = model(&[r#"{"level":"INFO","fields":{}}"#]);
        assert_eq!(model.events[0].fields, Ok(Vec::new()));
    }

    #[test]
    fn ids_index_their_arenas() {
        // Ids are one-based inside, so that `Option<Id>` costs no more than an
        // id; the round trip through `index` has to survive that.
        for index in [0, 1, 7, usize::MAX - 1] {
            assert_eq!(EventId::from_index(index).index(), index);
            assert_eq!(SpanId::from_index(index).index(), index);
            assert_eq!(FileId::from_index(index).index(), index);
            assert_eq!(DirectoryId::from_index(index).index(), index);
        }
        assert_eq!(
            std::mem::size_of::<Option<EventId>>(),
            std::mem::size_of::<EventId>()
        );
    }

    /// Every column there is. `Column` cannot be iterated, so a variant added
    /// without being added here is only caught by `stringify` and `value`
    /// failing to compile, not by these tests.
    const ALL_COLUMNS: [Column; 6] = [
        Column::Date,
        Column::Time,
        Column::Message,
        Column::Span,
        Column::Level,
        Column::Target,
    ];

    #[test]
    fn every_column_reads_back_from_the_name_it_prints() {
        for column in ALL_COLUMNS {
            let name = column.to_string();
            assert_eq!(name.parse::<Column>(), Ok(column), "`{name}`");
        }
    }

    #[test]
    fn the_columns_do_not_share_a_name() {
        // Two columns printing the same name would make the second one
        // unreachable, and the round trip above would still pass.
        for (i, column) in ALL_COLUMNS.iter().enumerate() {
            let name = column.to_string();
            assert!(!name.is_empty());
            assert!(
                !ALL_COLUMNS[..i].iter().any(|c| c.to_string() == name),
                "duplicate name `{name}`"
            );
        }
    }

    #[test]
    fn a_name_which_is_no_column_is_reported_with_the_name() {
        assert_eq!("".parse::<Column>(), Err("no column named ``".to_owned()));
        assert_eq!(
            "thread".parse::<Column>(),
            Err("no column named `thread`".to_owned())
        );
    }

    #[test]
    fn a_column_name_is_matched_whole_and_as_printed() {
        // Neither a prefix nor a different case: unlike a command name, which
        // is matched on a prefix as a convenience for typing, a column name
        // comes from a session file or from a command's arguments, where it
        // has to mean exactly one thing.
        for name in ["tim", "times", "Time", "TIME", " time", "time "] {
            assert!(name.parse::<Column>().is_err(), "`{name}`");
        }
    }
    // Three events whose time order, level order and message order all differ,
    // so a test can tell which column a table was sorted by.
    const FIRST_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"c"}}"#;
    const SECOND_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"ERROR","fields":{"message":"a"}}"#;
    const THIRD_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"DEBUG","fields":{"message":"b"}}"#;

    /// The table a state renders to.
    fn rendered(model: &Model, columns: &[Column], sort: &[(Column, Order)]) -> display::Table {
        let state = State {
            columns: columns.to_vec(),
            sort: sort.to_vec(),
            filter: None,
            search: None,
        };
        match model.render(&state) {
            display::Data::Table(table) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    /// The one column a table holds, row by row.
    fn column(table: &display::Table) -> Vec<&str> {
        table
            .rows
            .iter()
            .map(|row| {
                assert_eq!(
                    row.len(),
                    table.headers.len(),
                    "row is not the table's width"
                );
                row[0].as_str()
            })
            .collect()
    }

    #[test]
    fn events_are_sorted_by_a_column_which_is_not_displayed() {
        // The sort column's value is computed for the comparison and then
        // dropped: the table is still one column wide, and it is the message.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Level, Order::Ascending)],
        );

        assert_eq!(table.headers, ["message"]);
        assert_eq!(column(&table), ["b", "c", "a"]);
    }

    #[test]
    fn events_are_sorted_by_a_column_which_is_displayed() {
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Message, Order::Ascending)],
        );
        assert_eq!(column(&table), ["a", "b", "c"]);
    }

    #[test]
    fn a_later_sort_column_breaks_the_tie_the_first_leaves() {
        // Both events are at the same level, so the order is the one the time
        // gives -- and neither column is on show.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
            ],
        );

        // `MINIMAL` has no timestamp, and a missing value sorts first.
        assert_eq!(column(&table), ["b", "minimal", "c", "a"]);
    }

    #[test]
    fn an_empty_sort_leaves_the_events_in_the_order_they_were_read() {
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(&model, &[Column::Message], &[]);
        assert_eq!(column(&table), ["c", "a", "b"]);
    }

    #[test]
    fn a_column_sorted_by_twice_over_is_only_one_column_of_values() {
        // The sort columns are looked up in the displayed ones first, so a
        // column on show is not computed again to sort by -- and a column
        // sorted by does not widen the table.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message, Column::Level],
            &[
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
            ],
        );

        // `level` is sorted by, so its heading carries the arrow.
        assert_eq!(table.headers, ["message", "level ▲"]);
        assert_eq!(table.rows[0], ["b", "debug"]);
        assert!(table.rows.iter().all(|row| row.len() == 2));
    }

    #[test]
    fn a_descending_column_reads_the_other_way() {
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Level, Order::Descending)],
        );

        assert_eq!(column(&table), ["a", "c", "b"]);
    }

    #[test]
    fn a_missing_value_moves_to_the_other_end_of_a_descending_column() {
        // A missing value sorts first ascending, so it has to sort last
        // descending: pinning it to one end would make the two orders
        // something other than each other's reverse.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
        let ascending = rendered(
            &model,
            &[Column::Message],
            &[(Column::Time, Order::Ascending)],
        );
        let descending = rendered(
            &model,
            &[Column::Message],
            &[(Column::Time, Order::Descending)],
        );

        assert_eq!(column(&ascending), ["minimal", "a", "b", "c"]);
        assert_eq!(column(&descending), ["c", "b", "a", "minimal"]);
    }

    #[test]
    fn only_one_sort_column_decides_a_pair_of_rows() {
        // The second column breaks only the ties the first leaves, so
        // reversing the first reverses the whole table even though the second
        // still reads forwards.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[
                (Column::Level, Order::Descending),
                (Column::Message, Order::Ascending),
            ],
        );

        assert_eq!(column(&table), ["a", "c", "b"]);
    }

    #[test]
    fn a_sorted_column_heading_says_which_way_it_reads() {
        let model = model(&[FIRST_READ]);
        let table = rendered(
            &model,
            &[Column::Message, Column::Level, Column::Target],
            &[
                (Column::Level, Order::Descending),
                (Column::Message, Order::Ascending),
            ],
        );

        assert_eq!(table.headers, ["message ▲", "level ▼", "target"]);
    }

    #[test]
    fn a_column_sorted_by_but_not_displayed_marks_no_heading() {
        // There is no heading to mark, and the ones which are there are not
        // the column which put the events in this order.
        let model = model(&[FIRST_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Level, Order::Descending)],
        );

        assert_eq!(table.headers, ["message"]);
    }

    // Four events which differ in level, target, span and whether they have a
    // timestamp at all, so a filter can pick any one of them out.
    const WARNING: &str = r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"WARN","fields":{"message":"slow query"},"target":"demo::db","span":{"name":"query"},"spans":[{"name":"query"}]}"#;
    const FAILURE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"ERROR","fields":{"message":"job failed"},"target":"demo::worker"}"#;
    const NOTE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"listening"},"target":"demo::server"}"#;
    const UNTIMED: &str = r#"{"level":"INFO","fields":{"message":"minimal"},"target":"demo"}"#;

    /// The messages a filter leaves, in the order they are drawn.
    fn filtered(model: &Model, filter: &str) -> Vec<String> {
        let args = crate::cmd::args::parse_args(filter).expect("the filter parses");
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: Some(Predicate::parse(&args).expect("the filter is a predicate")),
            search: None,
        };
        let display::Data::Table(table) = model.render(&state) else {
            panic!("not a table: `{filter}`");
        };
        table
            .rows
            .into_iter()
            .map(|mut row| row.remove(0))
            .collect()
    }

    #[test]
    fn a_comparison_keeps_the_events_which_pass_it() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        // A level compares by severity, not by the way its name spells: the
        // text is read as a level because it is being compared with one.
        assert_eq!(
            filtered(&model, "level >= warn"),
            ["slow query", "job failed"]
        );
        assert_eq!(filtered(&model, "level == error"), ["job failed"]);
        // And a string compares as a string.
        // A target holds `::`, which starts a pair unless it is quoted.
        assert_eq!(
            filtered(&model, "target > 'demo::s'"),
            ["job failed", "listening"]
        );
    }

    #[test]
    fn a_column_on_its_own_asks_whether_the_event_has_one() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        assert_eq!(filtered(&model, "span"), ["slow query"]);
        // Sorted by time, and the event with no timestamp sorts first.
        assert_eq!(
            filtered(&model, "!span"),
            ["minimal", "job failed", "listening"]
        );
        assert_eq!(filtered(&model, "!time"), ["minimal"]);
    }

    #[test]
    fn holding_text_searches_what_a_column_is_drawn_with() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        assert_eq!(filtered(&model, "message >> query"), ["slow query"]);
        assert_eq!(
            filtered(&model, "target >> 'demo::'"),
            ["slow query", "job failed", "listening"]
        );
        // The time is searched as it is shown, which is the only text there
        // is to search: the value itself is one instant.
        assert_eq!(
            filtered(&model, "time >> '07:04:38.000002'"),
            ["job failed"]
        );
    }

    #[test]
    fn a_test_which_cannot_be_answered_is_failed() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        // The event with no timestamp fails both the comparison and its
        // negation, which is what makes `!` rather than `!=` the way to ask
        // for the events a test leaves out.
        assert_eq!(
            filtered(&model, "time != '2026-08-24T07:04:38.000001Z'"),
            ["job failed", "listening"]
        );
        assert_eq!(
            filtered(&model, "!(time == '2026-08-24T07:04:38.000001Z')"),
            ["minimal", "job failed", "listening"]
        );
        // Two kinds which do not compare answer nothing rather than
        // everything.
        assert!(filtered(&model, "level > 3").is_empty());
        assert!(filtered(&model, "message == 3").is_empty());
    }

    #[test]
    fn a_timestamp_compares_with_the_text_of_one() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        // A timestamp holds `-` and `:`, so it has to be quoted to be one
        // atom -- and then it is a string, read as a timestamp because it is
        // being compared with one.
        assert_eq!(
            filtered(&model, "time > '2026-08-24T07:04:38.000002Z'"),
            ["listening"]
        );
        // Text which is no timestamp compares with none of them.
        assert!(filtered(&model, "time > yesterday").is_empty());
    }

    #[test]
    fn and_or_and_not_join_the_tests_they_are_written_between() {
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);

        assert_eq!(
            filtered(&model, "level >= warn & target >> db"),
            ["slow query"]
        );
        assert_eq!(filtered(&model, "level >= warn & !span"), ["job failed"]);
        assert_eq!(
            filtered(&model, "level == error | message >> listening"),
            ["job failed", "listening"]
        );
        assert_eq!(
            filtered(&model, "!(level >= warn)"),
            ["minimal", "listening"]
        );
    }

    #[test]
    fn a_filter_leaves_the_columns_and_the_order_alone() {
        // Filtering happens before the values are read, so a column which is
        // only used by the filter is not drawn, and what is left is still
        // sorted.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        let args = crate::cmd::args::parse_args("target >> 'demo::'").unwrap();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Level, Order::Descending)],
            filter: Some(Predicate::parse(&args).unwrap()),
            search: None,
        };
        let display::Data::Table(table) = model.render(&state) else {
            panic!("not a table");
        };

        assert_eq!(table.headers, ["message"]);
        assert_eq!(
            table.rows,
            [["job failed"], ["slow query"], ["listening"]]
                .map(|row| row.map(str::to_owned).to_vec())
        );
    }

    #[test]
    fn a_filter_which_nothing_passes_leaves_an_empty_table() {
        // The headers say what would be shown, and the count says nothing is
        // -- better than an empty screen which looks like no events were read.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        assert!(filtered(&model, "message >> nothing").is_empty());
    }

    /// The messages a search term leaves, in the order they are drawn.
    fn searched(model: &Model, term: &str) -> Vec<String> {
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: None,
            search: Some(term.to_owned()),
        };
        let display::Data::Table(table) = model.render(&state) else {
            panic!("not a table: `{term}`");
        };
        table
            .rows
            .into_iter()
            .map(|mut row| row.remove(0))
            .collect()
    }

    #[test]
    fn a_search_term_is_looked_for_in_every_column() {
        // One term, found in a different column each time: the message, the
        // span, the target, and the level -- which is drawn in lower case, so
        // that is how it is found.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(searched(&model, "slow"), ["slow query"]);
        assert_eq!(searched(&model, "query"), ["slow query"]);
        assert_eq!(searched(&model, "worker"), ["job failed"]);
        // The untimed event has no time, so it sorts before the one which has.
        assert_eq!(searched(&model, "info"), ["minimal", "listening"]);
    }

    #[test]
    fn a_column_which_is_not_displayed_is_searched_too() {
        // Only the message is drawn, and the term is in the target: which
        // columns are on show is how the table is read, not what the events
        // are.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(searched(&model, "::db"), ["slow query"]);
    }

    #[test]
    fn a_search_reads_a_column_as_it_is_drawn() {
        // A timestamp is one instant and the table shows two spellings of it,
        // so both are searchable -- and neither is the text the event was read
        // from.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(searched(&model, "07:04:38.000002"), ["job failed"]);
        assert_eq!(
            searched(&model, "2026-08-24"),
            ["slow query", "job failed", "listening"]
        );
    }

    #[test]
    fn a_search_is_case_sensitive() {
        // As `>>` is: the two look for text the same way, so a term which
        // finds nothing here would find nothing written as a filter either.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        assert!(searched(&model, "Query").is_empty());
        assert!(searched(&model, "WARN").is_empty());
    }

    #[test]
    fn a_search_and_a_filter_both_have_to_pass() {
        // Either one alone keeps more than the two of them together do, so
        // this is the check that the search narrows the filtered table rather
        // than replacing what it left.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
        let args = crate::cmd::args::parse_args("level >= warn").unwrap();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: Some(Predicate::parse(&args).unwrap()),
            search: Some("demo".to_owned()),
        };
        let display::Data::Table(table) = model.render(&state) else {
            panic!("not a table");
        };

        assert_eq!(
            filtered(&model, "level >= warn"),
            ["slow query", "job failed"]
        );
        assert_eq!(
            searched(&model, "demo"),
            ["minimal", "slow query", "job failed", "listening"]
        );
        assert_eq!(
            table.rows,
            [["slow query"], ["job failed"]].map(|row| row.map(str::to_owned).to_vec())
        );
    }

    #[test]
    fn sorting_by_date_does_not_render_it() {
        // `date` and `time` read the same value, so sorting by one of them
        // orders the table without putting the other's text in it.
        let model = model(&[FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Date, Order::Ascending)],
        );
        assert_eq!(column(&table), ["a", "b", "c"]);
    }
}
