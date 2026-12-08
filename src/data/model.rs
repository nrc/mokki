use std::{
    borrow::Borrow,
    collections::HashMap,
    fmt,
    fmt::Write,
    hash::{DefaultHasher, Hash, Hasher},
    num::NonZeroUsize,
    sync::Arc,
};

use jiff::Timestamp;
use serde_json::{Map, Value as JsonValue};

use crate::data::json::{self, Level};

pub struct Model {
    events: Vec<Event>,
    spans: Vec<Span>,
    files: Vec<File>,
    directories: Vec<Directory>,
    /// The anonymous directory every path hangs off; see [`Directory`].
    root_directory: DirectoryId,
    by_thread: Vec<(Thread, Vec<EventId>)>,
    root_spans: Vec<SpanId>,
    /// Every field name the events carry, in alphabetical order.
    ///
    /// Which fields there are is not known until the events have been read,
    /// so this is what `field(name)` can be asked for and what the `fields`
    /// command lists; see [`Model::field_names`].
    field_names: Vec<String>,
    /// Every field name the spans carry, in alphabetical order, which plain
    /// `fields` lists beside the events' and `fields by span` alone. Kept
    /// apart from `field_names` since `field(name)` reads an event's fields
    /// and not its spans'. Kept as the spans arrive for the same reason as
    /// `field_names`.
    span_field_names: Vec<String>,
    /// Every kind of event there is, ordered by message and then by field
    /// names, for `fields by event` to list. Kept as the events arrive for
    /// the same reason as `field_names`.
    event_kinds: Vec<EventKind>,
    /// Every target the events carry, in alphabetical order, for the `targets`
    /// command to list. Kept as the events arrive for the same reason as
    /// `field_names`. Shared with the events which carry each one.
    targets: Vec<Arc<str>>,
    /// Whether any event is outside every span, for the `spans` command to
    /// list a line for them. Kept as the events arrive for the same reason as
    /// `field_names`.
    unspanned: bool,
    /// Whether any event is on no thread the `thread` column can show, for
    /// `navigate threads` to list a line for them. Kept as the events arrive
    /// for the same reason as `field_names`.
    threadless: bool,

    /// Interning tables. A span is keyed as [`write_span_key`] writes it.
    span_ids: HashMap<String, SpanId>,
    /// The spans whose names start with each [`id_prefix`], in the order
    /// they were interned: which number each one's id is given.
    span_prefixes: HashMap<String, Vec<SpanId>>,
    file_ids: HashMap<String, FileId>,
    thread_ids: HashMap<String, usize>,

    /// The hash of everything above, kept up to date as it arrives by
    /// [`Model::mix`] rather than worked out on every [`Hash`] of the model --
    /// which is asked for whenever a rendering has to be checked against the
    /// data it was made from, and would otherwise walk every event each time.
    hash: u64,
    /// Where a span's key is written to be looked up, kept so that looking up
    /// a span already seen, as nearly every event does, allocates nothing.
    span_key: String,
}

/// The stored hash and nothing else; see [`Model::mix`].
impl Hash for Model {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.hash.hash(state);
    }
}

impl Model {
    /// The model's hash on its own; see [`Model::hash`](struct@Model).
    pub fn get_hash(&self) -> u64 {
        self.hash
    }

    /// Fold `value` into the stored hash.
    ///
    /// Everything the model holds follows from the sequence of events pushed
    /// to it, the spans and files they bring in being numbered in the order
    /// they arrive. So folding in each event, each new span's key and each new
    /// file's name, as they arrive, hashes the whole of it without walking it
    /// again. The span's key and file's name are needed alongside the event,
    /// which names them only by id.
    fn mix(&mut self, value: impl Hash) {
        let mut hasher = DefaultHasher::new();
        self.hash.hash(&mut hasher);
        value.hash(&mut hasher);
        self.hash = hasher.finish();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EventId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SpanId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileId(NonZeroUsize);
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct DirectoryId(NonZeroUsize);

#[derive(Debug, Clone, PartialEq, Hash)]
pub struct Event {
    pub(super) span: Option<SpanId>,
    pub time: Option<Timestamp>,
    pub level: Option<Level>,
    pub target: Option<Arc<str>>,
    pub(super) file: Option<FileId>,
    pub line_number: Option<u32>,
    pub thread: Option<Thread>,
    pub fields: Result<Vec<(String, Value)>, String>,
}

impl Event {
    /// One of the fields the log line carried, by name.
    ///
    /// The message is one of them, so `field(message)` and `message` read the
    /// same thing; the fields are kept as tracing wrote them rather than with
    /// the ones which have columns of their own taken out.
    pub(super) fn field(&self, name: &str) -> Option<&Value> {
        field(&self.fields, name)
    }

    pub(super) fn message(&self) -> Option<&str> {
        self.field("message")?.string().map(String::as_str)
    }
}

/// The field `name` out of an event's or a span's fields; none at all where
/// the subscriber failed to render them.
fn field<'a>(fields: &'a Result<Vec<(String, Value)>, String>, name: &str) -> Option<&'a Value> {
    fields
        .as_ref()
        .ok()?
        .iter()
        .find(|(f, _)| f == name)
        .map(|(_, v)| v)
}

/// Events which have the same message and carry fields of the same names,
/// taken to be one event logged from one place.
///
/// tracing's JSON names no callsite, and the file and line are behind builder
/// flags which are often off, so this is the nearest thing to one there is to
/// read. A message with values formatted into it makes every event its own
/// kind, which is what those events look like from here.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventKind {
    /// `None` for events with no message, or one which is not a string.
    pub message: Option<String>,
    /// In alphabetical order, whatever order the log line wrote them in, so
    /// that two events carrying the same fields are one kind. The message is
    /// one of them, as it is in [`Model::field_names`].
    pub fields: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Hash)]
pub struct File {
    /// The path as the formatter emitted it, not just the last component.
    pub name: String,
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
#[derive(Debug, Clone, PartialEq, Hash)]
pub struct Directory {
    name: String,
    parent: Option<DirectoryId>,
    subdirectories: Vec<DirectoryId>,
    files: Vec<FileId>,
}

/// What goes between two span ids in a span's path: `outer |> inner.2`.
pub const SPAN_SEPARATOR: &str = " |> ";

/// How many characters of a span's name its id is made of.
pub const SPAN_ID_WIDTH: usize = 8;

/// The start of a span's name its id is made of: its first
/// [`SPAN_ID_WIDTH`] characters, or all of a shorter one.
pub fn id_prefix(name: &str) -> &str {
    match name.char_indices().nth(SPAN_ID_WIDTH) {
        Some((at, _)) => &name[..at],
        None => name,
    }
}

#[derive(Debug, Clone, PartialEq, Hash)]
pub struct Span {
    pub name: String,
    pub fields: Result<Vec<(String, Value)>, String>,
    /// What tells the span from every other: the [`id_prefix`] of its name
    /// and a number, `request.2`, counted from nought among the spans whose
    /// names start the same, in the order they were first seen.
    ///
    /// Two spans of one name -- the same function called twice, with
    /// different fields -- have one path of names, and a filter could not
    /// ask for one without the other. The first is numbered too, though it
    /// may never share its prefix, so that a span seen later leaves its id
    /// alone; a typed path may leave the `.0` off, see
    /// [`crate::data::filter::span_path`].
    pub id: String,
    /// The ids of the spans from the root down to this one, joined by
    /// [`SPAN_SEPARATOR`]: what a filter compares the `span` column with.
    pub(super) path: String,

    first_time: Option<Timestamp>,
    last_time: Option<Timestamp>,
    parent: Option<SpanId>,
    children: Vec<SpanId>,
    events: Vec<EventId>,
}

impl Span {
    /// The spans opened inside this one, in the order they started -- which
    /// is the order of their first events, since tracing's JSON records no
    /// span's opening, only the events inside it. Those with no timed event
    /// come first.
    pub(super) fn children(&self) -> &[SpanId] {
        &self.children
    }

    /// The events recorded directly in this span, and not in any span inside
    /// it, in time order.
    pub(super) fn events(&self) -> &[EventId] {
        &self.events
    }

    /// The span this one is inside, if it is inside one.
    pub(super) fn parent(&self) -> Option<SpanId> {
        self.parent
    }

    /// One of the span's own fields, by name; none at all where the
    /// subscriber failed to render them.
    pub(super) fn field(&self, name: &str) -> Option<&Value> {
        field(&self.fields, name)
    }

    /// The time of the earliest event in this span or in any span inside it,
    /// which is as near to when it opened as tracing's JSON records.
    pub(super) fn first_time(&self) -> Option<Timestamp> {
        self.first_time
    }

    /// The time of the latest event in this span or in any span inside it,
    /// which is as near to when it closed as tracing's JSON records.
    pub(super) fn last_time(&self) -> Option<Timestamp> {
        self.last_time
    }
}

/// Threads sort by id, or by name when the formatter emitted no id -- which
/// is what the derived order does, the fields being in that order. An unknown
/// id orders before every known one, since `None` does, so the two kinds do
/// not interleave.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Thread {
    pub(super) id: Option<u64>,
    pub(super) name: Option<Arc<str>>,
}

impl Thread {
    /// What the `thread` column draws: the name, or the id where there is no
    /// name. `None` for a thread with neither, which the column shows as
    /// empty.
    pub fn label(&self) -> Option<String> {
        match self {
            Thread {
                name: Some(name), ..
            } => Some(name.to_string()),
            Thread { id: Some(id), .. } => Some(id.to_string()),
            Thread { .. } => None,
        }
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

/// Hashed by hand for the float, which has no `Hash` of its own: two floats
/// which are equal here have the same bits, since `PartialEq` on `Value`
/// compares them bitwise-equal values too -- except `NaN`, which is equal to
/// nothing, so hashing it as its bits is sound if unhelpful.
impl Hash for Value {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::mem::discriminant(self).hash(state);
        match self {
            Value::Null => {}
            Value::String(s) => s.hash(state),
            Value::Int(i) => i.hash(state),
            Value::Float(f) => f.to_bits().hash(state),
            Value::Array(vs) => vs.hash(state),
            Value::Object(fields) => fields.hash(state),
        }
    }
}

/// A field written back out as close to the JSON it came from as makes a cell
/// worth reading: quotes are left off a string, since the cell is the value
/// and not a fragment of a document, but the brackets of a list or an object
/// are kept, since without them there is no telling one from a string.
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Null => f.write_str("null"),
            Value::String(s) => f.write_str(s),
            Value::Int(i) => write!(f, "{i}"),
            Value::Float(x) => write!(f, "{x}"),
            Value::Array(values) => {
                f.write_str("[")?;
                for (i, v) in values.iter().enumerate() {
                    if i != 0 {
                        f.write_str(", ")?;
                    }
                    v.fmt(f)?;
                }
                f.write_str("]")
            }
            Value::Object(fields) => {
                f.write_str("{")?;
                for (i, (name, v)) in fields.iter().enumerate() {
                    if i != 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{name}: {v}")?;
                }
                f.write_str("}")
            }
        }
    }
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
            pub(crate) fn from_index(index: usize) -> $ty {
                $ty(NonZeroUsize::new(index + 1).expect("index + 1 is never zero"))
            }

            pub(crate) fn index(self) -> usize {
                self.0.get() - 1
            }
        }
    )*};
}

id_index!(EventId, SpanId, FileId, DirectoryId);

impl Default for Model {
    fn default() -> Model {
        Model::new()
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
            field_names: Vec::new(),
            span_field_names: Vec::new(),
            event_kinds: Vec::new(),
            targets: Vec::new(),
            unspanned: false,
            threadless: false,
            span_ids: HashMap::new(),
            span_prefixes: HashMap::new(),
            file_ids: HashMap::new(),
            thread_ids: HashMap::new(),
            hash: 0,
            span_key: String::new(),
        }
    }

    pub(super) fn span(&self, id: SpanId) -> &Span {
        &self.spans[id.index()]
    }

    pub(super) fn event(&self, id: EventId) -> &Event {
        &self.events[id.index()]
    }

    /// The id of an event borrowed from [`Model::events`].
    pub(super) fn event_id(&self, event: &Event) -> EventId {
        let index = self.events.element_offset(event);
        EventId::from_index(index.expect("an event of this model"))
    }

    /// The names of the fields an event carries, message and all, in
    /// alphabetical order, as its [`EventKind`] has them.
    pub fn event_field_names(&self, id: EventId) -> Vec<&str> {
        let mut names: Vec<&str> = match &self.event(id).fields {
            Ok(fields) => fields.iter().map(|(name, _)| name.as_str()).collect(),
            Err(_) => Vec::new(),
        };
        names.sort_unstable();
        names
    }

    /// An event's message, if it has one which is a string, as its
    /// [`EventKind`] has it.
    pub fn event_message(&self, id: EventId) -> Option<&str> {
        self.event(id).message()
    }

    /// The spans no other span encloses, in the order they started; see
    /// [`Span::children`].
    pub(super) fn root_spans(&self) -> &[SpanId] {
        &self.root_spans
    }

    pub(super) fn file(&self, id: FileId) -> &File {
        &self.files[id.index()]
    }

    /// The events, in the order they are drawn in; [`display::render`] reads
    /// them through this.
    ///
    /// [`display::render`]: crate::data::display::render
    pub(super) fn events(&self) -> &[Event] {
        &self.events
    }

    /// Every field name the events carry, in alphabetical order; see
    /// [`Model::field_names`](Self::field_names) on the struct.
    pub fn field_names(&self) -> &[String] {
        &self.field_names
    }

    /// Every field name the spans carry, in alphabetical order; see
    /// [`Model::span_field_names`](Self::span_field_names) on the struct.
    pub fn span_field_names(&self) -> &[String] {
        &self.span_field_names
    }

    /// Every kind of event there is, ordered by message and then by field
    /// names.
    pub fn event_kinds(&self) -> &[EventKind] {
        &self.event_kinds
    }

    /// Every target the events carry, in alphabetical order; see
    /// [`Model::targets`](Self::targets) on the struct.
    pub fn targets(&self) -> &[Arc<str>] {
        &self.targets
    }

    /// Every source file the events name, as the formatter emitted it, in
    /// alphabetical order, for the `dirs` command to list.
    pub fn filenames(&self) -> Vec<String> {
        let mut names: Vec<String> = self.files.iter().map(|f| f.name.clone()).collect();
        names.sort();
        names
    }

    /// The path of every span, in alphabetical order, for `navigate spans`
    /// to list. A span's path is its own, since it is made of ids.
    pub fn span_paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self.spans.iter().map(|s| s.path.clone()).collect();
        paths.sort();
        paths
    }

    /// The path of every span beside its name and the id it is drawn with
    /// where its id is drawn: without its `.0` where no other span's name
    /// starts the same, since then there is nothing to tell it from.
    pub fn span_names(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.spans.iter().map(|s| {
            let shared = self.span_prefixes[id_prefix(&s.name)].len() > 1;
            let id = match shared {
                true => s.id.as_str(),
                false => id_prefix(&s.name),
            };
            (s.path.as_str(), s.name.as_str(), id)
        })
    }

    /// Every span, in the order they were first seen, as the place of its
    /// parent in the same list, its name, and the names of its fields in
    /// alphabetical order: for `fields by span` to gather into a tree. A
    /// span whose fields the subscriber failed to render has none.
    ///
    /// A parent is always seen before the spans inside it, so it is always
    /// earlier in the list.
    pub fn span_fields(&self) -> impl Iterator<Item = (Option<usize>, &str, Vec<&str>)> {
        self.spans.iter().map(|s| {
            let mut names: Vec<&str> = match &s.fields {
                Ok(fields) => fields.iter().map(|(name, _)| name.as_str()).collect(),
                Err(_) => Vec::new(),
            };
            names.sort_unstable();
            (s.parent.map(SpanId::index), s.name.as_str(), names)
        })
    }

    /// Whether any event is outside every span.
    pub fn has_unspanned(&self) -> bool {
        self.unspanned
    }

    /// Every thread the events are on, as the `thread` column draws it -- by
    /// name, or by id where it has none -- in the order the threads are kept
    /// in, for `navigate threads` to list.
    ///
    /// Threads with the same name are listed once, the way the column draws
    /// them the same: a pool of workers is one name and many ids.
    pub fn thread_labels(&self) -> Vec<String> {
        let mut labels: Vec<String> = Vec::new();
        for label in self.by_thread.iter().filter_map(|(t, _)| t.label()) {
            if !labels.contains(&label) {
                labels.push(label);
            }
        }
        labels
    }

    /// Whether `label` is drawn for a thread with an id and no name, so that
    /// a filter has to ask for it as the number it is: `thread == "7"` is
    /// the thread named `7`, and not the one numbered 7.
    pub fn is_unnamed_thread(&self, label: &str) -> bool {
        self.by_thread
            .iter()
            .any(|(t, _)| t.name.is_none() && t.id.is_some_and(|id| id.to_string() == label))
    }

    /// Whether any event is on no thread, or on one with neither half known:
    /// the events `!thread` keeps.
    pub fn has_threadless(&self) -> bool {
        self.threadless
    }

    /// How many events the model holds.
    ///
    /// Separate from [`events`](Self::events), which is the rendering's and
    /// which nothing outside this module needs: the status bar counts what a
    /// reread found without looking at any of it, and the tests in other
    /// modules count what they put in.
    pub(crate) fn event_count(&self) -> usize {
        self.events.len()
    }

    /// Add the kind of an event carrying `fields` to the kinds there are, if
    /// it is not one of them yet.
    ///
    /// Looked for with borrowed text, so the common case -- a kind already
    /// seen -- builds no strings.
    fn intern_kind(&mut self, fields: &[(String, Value)]) {
        let message = fields
            .iter()
            .find(|(name, _)| name == "message")
            .and_then(|(_, value)| value.string())
            .map(String::as_str);
        let mut names: Vec<&str> = fields.iter().map(|(name, _)| name.as_str()).collect();
        names.sort_unstable();

        let found = self.event_kinds.binary_search_by(|kind| {
            kind.message.as_deref().cmp(&message).then_with(|| {
                kind.fields
                    .iter()
                    .map(String::as_str)
                    .cmp(names.iter().copied())
            })
        });
        if let Err(at) = found {
            let kind = EventKind {
                message: message.map(str::to_owned),
                fields: names.into_iter().map(str::to_owned).collect(),
            };
            self.event_kinds.insert(at, kind);
        }
    }

    /// Add one deserialized event, interning its spans, source file and thread.
    pub fn push(&mut self, event: &json::Event) -> EventId {
        let id = EventId::from_index(self.events.len());
        let time = event.timestamp.as_deref().and_then(parse_timestamp);

        let span = self.intern_span_path(event, time);
        self.unspanned |= span.is_none();
        let file = event.filename.as_deref().map(|name| self.intern_file(name));
        let thread = self.intern_thread(event, id, time);
        self.threadless |= thread.as_ref().and_then(Thread::label).is_none();

        let fields = event_fields(event);
        for (name, _) in &fields {
            insert_sorted(&mut self.field_names, name);
        }
        self.intern_kind(&fields);
        let target = event.target.as_deref().map(|target| {
            let at = match self.targets.binary_search_by(|seen| (**seen).cmp(target)) {
                Ok(at) => at,
                Err(at) => {
                    self.targets.insert(at, Arc::from(target));
                    at
                }
            };
            Arc::clone(&self.targets[at])
        });

        let event = Event {
            span,
            time,
            level: event.level,
            target,
            file,
            line_number: event.line_number,
            thread,
            fields: Ok(fields),
        };
        self.mix(&event);
        self.events.push(event);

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

            // Every span on the path was still open when the event was
            // recorded, so each one started no later than this and ended no
            // earlier.
            if let Some(time) = time {
                self.lower_first_time(id, time);
                // Nothing is ordered by the last time, so unlike the first it
                // moves no span.
                let last = &mut self.spans[id.index()].last_time;
                if last.is_none_or(|last| last < time) {
                    *last = Some(time);
                }
            }

            parent = Some(id);
        }

        parent
    }

    fn intern_span(&mut self, parent: Option<SpanId>, span: &json::Span) -> SpanId {
        let mut key = std::mem::take(&mut self.span_key);
        write_span_key(&mut key, parent, span);
        if let Some(&id) = self.span_ids.get(key.as_str()) {
            self.span_key = key;
            return id;
        }
        self.mix(&key);

        let id = SpanId::from_index(self.spans.len());
        if span.field_error.is_none() {
            for name in span.fields.keys() {
                insert_sorted(&mut self.span_field_names, name);
            }
        }
        let prefix = id_prefix(&span.name).to_owned();
        let sharing = self.span_prefixes.entry(prefix.clone()).or_default();
        let span_id = format!("{prefix}.{}", sharing.len());
        sharing.push(id);
        self.spans.push(Span {
            name: span.name.clone(),
            path: self.child_path(parent, &span_id),
            id: span_id,
            fields: match &span.field_error {
                Some(error) => Err(error.clone()),
                None => Ok(fields(&span.fields)),
            },
            first_time: None,
            last_time: None,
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
        self.span_ids.insert(key.clone(), id);
        self.span_key = key;

        id
    }

    /// The path of a span with this id inside `parent`.
    fn child_path(&self, parent: Option<SpanId>, id: &str) -> String {
        match parent {
            Some(parent) => format!("{}{SPAN_SEPARATOR}{id}", self.span(parent).path),
            None => id.to_owned(),
        }
    }

    fn intern_file(&mut self, name: &str) -> FileId {
        if let Some(&id) = self.file_ids.get(name) {
            return id;
        }
        self.mix(name);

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
                    name: event.thread_name.as_deref().map(Arc::from),
                };

                let index = self
                    .by_thread
                    .partition_point(|(other, _)| *other <= thread);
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

/// Tests in every module build a model out of lines of tracing's JSON.
#[cfg(test)]
impl Model {
    /// A model of the events on `lines`, one line of tracing's JSON each.
    pub(crate) fn from_lines<S: AsRef<str>>(lines: impl IntoIterator<Item = S>) -> Model {
        lines
            .into_iter()
            .map(|line| serde_json::from_str::<json::Event>(line.as_ref()).unwrap())
            .collect()
    }
}

/// Owned or borrowed: a reread of files has the events already, and a
/// command's events are handed over as they arrive.
impl<E: Borrow<json::Event>> Extend<E> for Model {
    fn extend<I: IntoIterator<Item = E>>(&mut self, events: I) {
        for event in events {
            self.push(event.borrow());
        }
    }
}

impl<E: Borrow<json::Event>> FromIterator<E> for Model {
    fn from_iter<I: IntoIterator<Item = E>>(events: I) -> Model {
        let mut model = Model::new();
        model.extend(events);
        model
    }
}

/// Add `name` to a list kept in alphabetical order, if it is not there yet.
///
/// Kept in order as they are inserted rather than sorted afterwards, the way
/// every other list here is: events arrive as they are read, and there is no
/// point at which they stop.
fn insert_sorted(names: &mut Vec<String>, name: &str) {
    if let Err(at) = names.binary_search_by(|seen| seen.as_str().cmp(name)) {
        names.insert(at, name.to_owned());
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

/// Write a span's identity into `key`, in place of what was there: its
/// parent, its name, and its fields.
///
/// tracing's JSON output carries no span ids, only a name and fields repeated
/// on every event recorded within the span, so identity has to be inferred.
/// Two events name the same span exactly when their whole root-to-leaf paths
/// agree; including the parent in the key makes that comparison recursive.
///
/// `serde_json::Map` is a `BTreeMap` here, so iteration is by sorted key and
/// the key does not depend on the order the fields were written in.
fn write_span_key(key: &mut String, parent: Option<SpanId>, span: &json::Span) {
    key.clear();
    // The name's length, so that no name can run on into the fields.
    let parent = parent.map_or(0, |p| p.0.get());
    let _ = write!(key, "{parent}:{}:{}", span.name.len(), span.name);
    if let Some(error) = &span.field_error {
        key.push('\u{1}');
        key.push_str(error);
    }
    for (name, value) in &span.fields {
        // `Display` for a `serde_json::Value` is compact JSON.
        let _ = write!(key, "\u{2}{name}\u{3}{value}");
    }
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
pub(super) fn parse_timestamp(timestamp: &str) -> Option<Timestamp> {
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

    const NESTED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361148Z","level":"WARN","fields":{"message":"in two spans","count":3,"ok":true,"ratio":1.5},"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    const FLATTENED: &str = r#"{"timestamp":"2026-08-24T07:04:38.361297Z","level":"WARN","message":"in two spans","count":3,"ok":true,"ratio":1.5,"target":"demo","filename":"src/main.rs","line_number":20,"span":{"user":"nrc","name":"inner"},"spans":[{"kind":"http","req_id":7,"name":"outer"},{"user":"nrc","name":"inner"}],"threadName":"main","threadId":"ThreadId(1)"}"#;

    const MINIMAL: &str = r#"{"level":"INFO","fields":{"message":"minimal"}}"#;

    #[test]
    fn the_field_names_are_gathered_as_the_events_are_read() {
        // In alphabetical order however the events arrived, and once each
        // however many events carry the same field. The message is one of
        // them, since `field(message)` reads it like any other.
        let repeated = Model::from_lines([MINIMAL, NESTED, MINIMAL]);
        assert_eq!(
            repeated.field_names(),
            ["count", "message", "ok", "ratio"].map(str::to_owned)
        );

        // An unrecognised top-level key is kept as a field, so it is a name
        // here too; a span's fields are not, since `field(name)` reads an
        // event's.
        let odd = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m"},"nonesuch":1,"spans":[{"kind":"http","name":"outer"}]}"#,
        ]);
        assert_eq!(
            odd.field_names(),
            ["message", "nonesuch"].map(str::to_owned)
        );

        assert!(Model::new().field_names().is_empty());
    }

    #[test]
    fn the_span_field_names_are_gathered_apart_from_the_events() {
        // Once each, however many spans carry one, and in alphabetical order
        // however the spans arrived. A name both carry is in both lists.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m","id":1},"spans":[{"name":"a","url":"/","id":2}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"a","url":"/x","id":3},{"name":"b","attempt":1}]}"#,
        ]);
        assert_eq!(model.field_names(), ["id", "message"].map(str::to_owned));
        assert_eq!(
            model.span_field_names(),
            ["attempt", "id", "url"].map(str::to_owned)
        );
        // Each span's own, beside its parent's place; the name is not a
        // field.
        assert_eq!(
            model.span_fields().collect::<Vec<_>>(),
            [
                (None, "a", vec!["id", "url"]),
                (None, "a", vec!["id", "url"]),
                (Some(1), "b", vec!["attempt"]),
            ]
        );
        // A span whose fields failed to render has none to list.
        let failed = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"a","field_error":"oops"}]}"#,
        ]);
        assert!(failed.span_field_names().is_empty());
        assert_eq!(
            failed.span_fields().collect::<Vec<_>>(),
            [(None, "a", vec![])]
        );
    }

    #[test]
    fn the_kinds_of_event_are_gathered_as_the_events_are_read() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"a","count":3,"route":"/api"}}"#,
            // The same fields in another order, with other values: the same
            // kind, since neither of those says where an event came from.
            r#"{"level":"INFO","fields":{"route":"/x","message":"a","count":4}}"#,
            // The same message and other fields, which is another kind.
            r#"{"level":"INFO","fields":{"message":"a","elapsed_ms":1.5}}"#,
            // No message, and a message which is not a string: neither has
            // one, so both are the same kind.
            r#"{"level":"INFO","fields":{"count":1}}"#,
            r#"{"level":"INFO","fields":{"message":7}}"#,
        ]);
        let kind = |message: Option<&str>, fields: &[&str]| EventKind {
            message: message.map(str::to_owned),
            fields: fields.iter().map(|f| f.to_string()).collect(),
        };
        // Ordered by message, the events with none first, and then by fields.
        assert_eq!(
            model.event_kinds(),
            [
                kind(None, &["count"]),
                kind(None, &["message"]),
                kind(Some("a"), &["count", "message", "route"]),
                kind(Some("a"), &["elapsed_ms", "message"]),
            ]
        );
        assert!(Model::new().event_kinds().is_empty());
    }

    #[test]
    fn the_targets_are_gathered_as_the_events_are_read() {
        // Once each, in alphabetical order however the events arrived; an
        // event with no target adds nothing, rather than an empty name.
        let other = r#"{"level":"INFO","target":"app::db","fields":{"message":"m"}}"#;
        let targets = Model::from_lines([NESTED, MINIMAL, other, NESTED]);
        assert_eq!(targets.targets(), ["app::db", "demo"].map(Arc::from));

        assert!(Model::from_lines([MINIMAL]).targets().is_empty());
    }

    #[test]
    fn whole_event() {
        let model = Model::from_lines([NESTED]);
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
                name: Some("main".into())
            })
        );
        assert_eq!(model.by_thread.len(), 1);
        assert_eq!(model.by_thread[0].1, [EventId::from_index(0)]);
    }

    #[test]
    fn span_path_becomes_a_tree() {
        let model = Model::from_lines([NESTED]);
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([NESTED, FLATTENED]);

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
        let model = Model::from_lines([a, b]);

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
        let model = Model::from_lines([a, b]);

        assert_eq!(model.spans.len(), 1);
    }

    #[test]
    fn span_list_and_current_span_agree() {
        // `with_span_list(false)` leaves only the innermost span, which has to
        // interoperate with the same span seen as a one-element list.
        let list = r#"{"level":"INFO","fields":{},"spans":[{"user":"nrc","name":"only"}]}"#;
        let current = r#"{"level":"INFO","fields":{},"span":{"user":"nrc","name":"only"}}"#;
        let model = Model::from_lines([list, current]);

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
        let model = Model::from_lines([
            &at("2026-08-24T07:04:39Z"),
            &at("2026-08-24T07:04:38Z"),
            &at("2026-08-24T07:04:40Z"),
        ]);

        let expected = Some(Timestamp::from_second(1787555078).unwrap());
        assert_eq!(model.spans[0].first_time, expected);
        assert_eq!(model.spans[1].first_time, expected);
    }

    #[test]
    fn last_time_is_the_latest_on_the_path() {
        let at = |t: &str| {
            format!(
                r#"{{"timestamp":"{t}","level":"INFO","fields":{{}},"spans":[{{"name":"outer"}},{{"name":"inner"}}]}}"#
            )
        };
        // Out of order, so the earlier event must not overwrite the later one.
        let model = Model::from_lines([
            &at("2026-08-24T07:04:39Z"),
            &at("2026-08-24T07:04:40Z"),
            &at("2026-08-24T07:04:38Z"),
        ]);

        let expected = Some(Timestamp::from_second(1787555080).unwrap());
        assert_eq!(model.spans[0].last_time, expected);
        assert_eq!(model.spans[1].last_time, expected);
    }

    #[test]
    fn an_outer_span_lasts_until_the_last_event_in_any_span_inside_it() {
        // The outer span's own event is the earliest, so its last time can only
        // come from the event recorded in the span inside it.
        let model = Model::from_lines([
            r#"{"timestamp":"2026-08-24T07:04:38Z","level":"INFO","fields":{},"spans":[{"name":"outer"}]}"#,
            r#"{"timestamp":"2026-08-24T07:04:40Z","level":"INFO","fields":{},"spans":[{"name":"outer"},{"name":"inner"}]}"#,
        ]);

        let expected = Some(Timestamp::from_second(1787555080).unwrap());
        assert_eq!(model.spans[0].last_time, expected);
        assert_eq!(model.spans[1].first_time, expected);
    }

    #[test]
    fn flattened_fields_are_found() {
        let model = Model::from_lines([FLATTENED]);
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
        let model =
            Model::from_lines([r#"{"level":"INFO","fields":{"message":"hi"},"nonstandard":1}"#]);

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
        let model = Model::from_lines([MINIMAL]);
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
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"field_error":"boom","name":"bad"}]}"#,
        ]);

        assert_eq!(model.spans[0].name, "bad");
        assert_eq!(model.spans[0].fields, Err("boom".to_owned()));
    }

    #[test]
    fn values() {
        let model = Model::from_lines([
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
        let model = Model::from_lines([one, two, one]);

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
    fn threads_are_labelled_as_the_thread_column_draws_them_and_once_each() {
        // Two threads sharing a name are one label, which `navigate` asks
        // for as the name; the thread with no name is labelled by its id.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"threadName":"worker","threadId":"ThreadId(3)"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"worker","threadId":"ThreadId(2)"}"#,
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(5)"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"5","threadId":"ThreadId(1)"}"#,
        ]);
        assert_eq!(model.thread_labels(), ["5", "worker"]);
        // `5` is also a name, but some thread is numbered 5 with none.
        assert!(model.is_unnamed_thread("5"));
        assert!(!model.is_unnamed_thread("1"));
        assert!(!model.is_unnamed_thread("worker"));
        assert!(!model.has_threadless());
    }

    #[test]
    fn an_event_on_a_thread_with_neither_half_known_is_threadless() {
        // `!thread` keeps it, so `navigate threads` lists it with the events
        // on no thread at all.
        let odd = Model::from_lines([r#"{"level":"INFO","fields":{},"threadId":"worker-3"}"#]);
        assert!(odd.has_threadless());
        assert!(odd.thread_labels().is_empty());
        let none = Model::from_lines([r#"{"level":"INFO","fields":{}}"#]);
        assert!(none.has_threadless());
    }

    #[test]
    fn thread_without_an_id_groups_by_name() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"threadName":"worker"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"worker"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 1);
        assert_eq!(model.by_thread[0].0.id, None);
        assert_eq!(model.by_thread[0].1.len(), 2);
    }

    #[test]
    fn unparseable_thread_id() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"threadId":"tokio-runtime-worker"}"#,
        ]);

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
            Model::from_lines([&format!(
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([&logged("first"), &logged("second"), &logged("third")]);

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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([&logged(3), &logged(1), &logged(10), &logged(2)]);

        let ids: Vec<_> = model.by_thread.iter().map(|(t, _)| t.id).collect();
        assert_eq!(ids, [Some(1), Some(2), Some(3), Some(10)]);
    }

    #[test]
    fn threads_without_an_id_are_ordered_by_name() {
        let named =
            |name: &str| format!(r#"{{"level":"INFO","fields":{{}},"threadName":"{name}"}}"#);
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([&in_file("a/b/one.rs"), &in_file("a/b/two.rs")]);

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
        let model = Model::from_lines([&in_file("src/main.rs"), &in_file("src/main.rs")]);

        assert_eq!(model.files.len(), 1);
        assert_eq!(model.directories.len(), 2);
        assert_eq!(model.directories[1].files.len(), 1);
        assert_eq!(model.files[0].events.len(), 2);
    }

    #[test]
    fn absolute_paths_keep_their_root() {
        let model = Model::from_lines([&in_file("/a/one.rs"), &in_file("a/two.rs")]);

        // The two `a`s are different directories.
        assert_eq!(
            tree(&model),
            ["/", "  a/", "    /a/one.rs", "a/", "  a/two.rs"]
        );
        assert_ne!(model.files[0].directory, model.files[1].directory);
    }

    #[test]
    fn directories_and_files_are_ordered_by_name() {
        let model = Model::from_lines([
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
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[],"span":{"name":"only"}}"#,
        ]);

        assert_eq!(model.spans.len(), 1);
        assert_eq!(model.spans[0].name, "only");
        assert_eq!(model.events[0].span, Some(SpanId::from_index(0)));
    }

    #[test]
    fn an_empty_span_list_alone_leaves_the_event_unparented() {
        let model = Model::from_lines([r#"{"level":"INFO","fields":{},"spans":[]}"#]);

        assert_eq!(model.events[0].span, None);
        assert!(model.spans.is_empty());
        assert!(model.root_spans.is_empty());
    }

    #[test]
    fn the_span_list_wins_over_the_current_span() {
        // Both are emitted when both flags are on. The list is the whole
        // stack, so it says strictly more than the innermost span alone.
        let model = Model::from_lines([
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
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"f"},{"name":"f"}]}"#,
        ]);

        // Same name and fields, but different depths, so not the same span.
        assert_eq!(model.spans.len(), 2);
        assert_eq!(model.spans[1].parent, Some(SpanId::from_index(0)));
        assert_eq!(model.root_spans, [SpanId::from_index(0)]);
    }

    #[test]
    fn a_field_error_tells_spans_apart() {
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"real"},"message":"stray"}"#,
        ]);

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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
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
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"threadId":"ThreadId(1)"}"#,
            r#"{"level":"INFO","fields":{},"threadName":"ThreadId(1)"}"#,
        ]);

        assert_eq!(model.by_thread.len(), 2);
    }

    #[test]
    fn events_with_no_thread_are_not_grouped_together() {
        let model = Model::from_lines([MINIMAL, MINIMAL]);

        assert!(model.by_thread.is_empty());
        assert!(model.events.iter().all(|e| e.thread.is_none()));
    }

    #[test]
    fn a_file_is_interned_by_its_whole_path() {
        // The same basename in two directories is two files.
        let model = Model::from_lines([&in_file("a/mod.rs"), &in_file("b/mod.rs")]);

        assert_eq!(model.files.len(), 2);
        assert_ne!(model.files[0].directory, model.files[1].directory);
        assert_eq!(model.files[0].name, "a/mod.rs");
    }

    #[test]
    fn a_path_that_is_only_a_directory() {
        // `file!()` never emits one, but a trailing separator must not panic
        // or lose the directories leading up to it.
        let model = Model::from_lines([&in_file("a/b/")]);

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
        let model = Model::from_lines([&in_file("main.rs")]);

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
    fn a_span_seen_only_without_a_time_keeps_none() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
            r#"{"timestamp":"4.2s","level":"INFO","fields":{},"spans":[{"name":"s"}]}"#,
        ]);

        // An unparseable timestamp is no timestamp, so nothing to order by.
        assert_eq!(model.spans[0].first_time, None);
        assert_eq!(model.spans[0].last_time, None);
        assert_eq!(model.spans[0].events.len(), 2);
    }

    #[test]
    fn an_event_field_map_may_be_empty() {
        let model = Model::from_lines([r#"{"level":"INFO","fields":{}}"#]);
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

    /// The hash is kept up to date as events arrive, and is the same for two
    /// models of the same events: the render cache is read against it, so a
    /// model rebuilt from unchanged files must not miss, and one which has
    /// moved must.
    #[test]
    fn a_model_is_hashed_by_the_events_pushed_to_it() {
        fn hashed(model: &Model) -> u64 {
            let mut hasher = DefaultHasher::new();
            model.hash(&mut hasher);
            hasher.finish()
        }

        let mut model = Model::new();
        let empty = hashed(&model);
        model.push(&event(MINIMAL));
        assert_ne!(hashed(&model), empty);
        assert_eq!(hashed(&model), hashed(&Model::from_lines([MINIMAL])));
        // Two events alike in every way but their spans' fields, which the
        // events name only by id.
        assert_ne!(
            hashed(&Model::from_lines([
                r#"{"fields":{},"span":{"name":"s","a":1}}"#
            ])),
            hashed(&Model::from_lines([
                r#"{"fields":{},"span":{"name":"s","a":2}}"#
            ])),
        );
    }

    /// The ids of the model's spans, and their paths, in the order they were
    /// interned.
    fn ids_and_paths(model: &Model) -> Vec<(&str, &str)> {
        model
            .spans
            .iter()
            .map(|s| (s.id.as_str(), s.path.as_str()))
            .collect()
    }

    #[test]
    fn a_span_s_id_is_the_start_of_its_name_and_a_number_counted_among_those_sharing_it() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"db"},{"name":"handle_request","n":1}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"handle_request","n":2}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"handle_response"}]}"#,
        ]);
        // `handle_request` and `handle_response` share their first eight
        // characters, so the third span numbers with the two of one name.
        assert_eq!(
            ids_and_paths(&model),
            [
                ("db.0", "db.0"),
                ("handle_r.0", "db.0 |> handle_r.0"),
                ("handle_r.1", "handle_r.1"),
                ("handle_r.2", "handle_r.2"),
            ]
        );
    }

    #[test]
    fn a_span_keeps_its_id_when_a_later_one_shares_its_prefix() {
        // A filter or a window naming `outer.0`, or anything inside it,
        // would name nothing once a second `outer` came along if the first
        // were only numbered then.
        let mut model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"outer"},{"name":"mid"}]}"#,
        ]);
        let before = ids_and_paths(&model)
            .into_iter()
            .map(|(id, path)| (id.to_owned(), path.to_owned()))
            .collect::<Vec<_>>();
        model.push(&event(
            r#"{"level":"INFO","fields":{},"spans":[{"name":"outer","n":2}]}"#,
        ));
        assert_eq!(
            ids_and_paths(&model),
            [
                (before[0].0.as_str(), before[0].1.as_str()),
                (before[1].0.as_str(), before[1].1.as_str()),
                ("outer.1", "outer.1"),
            ]
        );
        assert_eq!(before[1].1, "outer.0 |> mid.0");
    }

    #[test]
    fn a_span_is_drawn_with_its_bare_prefix_until_another_shares_it() {
        // The `.0` tells a span from nothing while it is alone, and from the
        // others once there are some.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"alone"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"twin","n":1}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"twin","n":2}]}"#,
        ]);
        assert_eq!(
            model.span_names().collect::<Vec<_>>(),
            [
                ("alone.0", "alone", "alone"),
                ("twin.0", "twin", "twin.0"),
                ("twin.1", "twin", "twin.1"),
            ]
        );
    }

    #[test]
    fn an_id_is_cut_by_characters_rather_than_bytes() {
        // `é` is two bytes, so eight bytes in would be an id of four.
        let model =
            Model::from_lines([r#"{"level":"INFO","fields":{},"spans":[{"name":"éééééééééé"}]}"#]);
        assert_eq!(model.spans[0].id, "éééééééé.0");
    }
}
