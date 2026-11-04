use std::{
    cmp::Ordering,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::Arc,
};

use jiff::Timestamp;

use crate::{
    cmd::{
        Column,
        predicate::{Atom, Predicate},
    },
    data::{
        filter::{Found, shown, span_found, span_matches},
        json::Level,
        model::{Event, Model, SPAN_SEPARATOR, Span, SpanId, Thread, Value},
    },
    session::{Order, State, ViewMode},
};

#[derive(Debug, Clone, Default)]
pub struct Data {
    /// The heading over each column. Empty for [`DataKind::None`], which has
    /// nothing yet to put headings over.
    pub headers: Vec<String>,
    pub kind: DataKind,
}

impl Data {
    /// Whether this is a table which came out with no rows in it, or a tree
    /// with nothing to draw; see [`Tree::is_empty`].
    ///
    /// Not the same as [`DataKind::None`], which is a model with nothing in it
    /// at all: this is events which were read and then all left out, and the
    /// two are shown differently -- see
    /// [`ViewState::set_content`](crate::session::ViewState::set_content).
    pub fn is_empty_table(&self) -> bool {
        match &self.kind {
            DataKind::Table(table) => table.rows.is_empty(),
            DataKind::Tree(tree) => tree.is_empty(),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub enum DataKind {
    /// Shared rather than copied: a rendering goes into the cache and onto the
    /// screen both. `Arc` and not `Rc` because the session it belongs to is
    /// read on the thread which rereads the input; see
    /// [`session::reload`](crate::session).
    Table(Arc<Table>),
    Tree(Arc<Tree>),
    Grouped(Vec<(String, Vec<String>, DataKind)>),
    #[default]
    None,
}

/// The spans view: every span, as a tree, with the events on show recorded in
/// each as a table of its own. Every table is drawn under the one row of
/// headings in [`Data::headers`], so they share its columns.
#[derive(Debug, Clone)]
pub struct Tree {
    /// The heading over the tree column, which is the `span` column's: the
    /// spans view draws it there rather than in a column of its own.
    pub heading: String,
    /// The path of the span whose children are the top of the tree, from the
    /// filter's window; see [`Predicate::span_window`]. `None` for the whole
    /// trace.
    pub window: Option<String>,
    /// The whole trace as a span: its children are the spans at the top of
    /// the tree -- the outermost ones, or the children of the window -- and
    /// its events those outside every span, which have nowhere else to be
    /// drawn. Those are held out by a window's filter, so are only ever on
    /// show without one.
    pub root: SpanNode,
}

impl Tree {
    /// Whether there is nothing to draw: no spans, and no event outside them
    /// on show. Every span is kept whether or not its events are, so a filter
    /// which leaves nothing in a model with spans is not an empty tree --
    /// unless it asks about a field, or there is a search, which leave out
    /// the spans they find nothing in; see [`span_nodes`].
    pub fn is_empty(&self) -> bool {
        self.root.children.is_empty() && self.root.events.rows.is_empty()
    }

    /// Every span's own row and every row of its table, depth first, for
    /// measuring the columns they all share -- all of them, and not only
    /// those on the screen, so that the columns hold still as the tree is
    /// walked.
    pub fn rows(&self) -> impl Iterator<Item = &Vec<String>> {
        self.root.rows()
    }
}

/// The name drawn for [`Tree::root`].
pub const ROOT_NAME: &str = "<root>";

/// One span in the [`Tree`], and the spans opened inside it.
#[derive(Debug, Clone)]
pub struct SpanNode {
    /// Which span this is, for the view to keep what it has opened and
    /// selected by as the tree is rendered again under it. `None` for the
    /// [`Tree::root`], which is no span of the model's.
    pub id: Option<SpanId>,
    pub name: String,
    /// The names from the outermost span down to this one, as a filter
    /// compares the `span` column with. Empty for the root, which no path
    /// can name.
    pub path: String,
    /// The span's own cells, a column to each heading: what it has of its
    /// own for a column, and nothing for the columns only an event fills.
    pub row: Vec<String>,
    /// Where the search and highlighted terms are in [`SpanNode::row`], as
    /// [`Table::found`] has them for a row.
    pub found: Vec<(usize, Range<usize>)>,
    /// Where the search and highlighted terms are in the name, in
    /// characters. Apart from [`SpanNode::found`] because the name is drawn
    /// in the tree column, which is not one of the row's.
    pub name_found: Vec<Range<usize>>,
    /// The events on show recorded directly in this span. No rows for a span
    /// whose events the filter left out, or which has none of its own.
    pub events: Table,
    /// The spans inside this one, in the order the state sorts by and then
    /// the order they started.
    pub children: Vec<SpanNode>,
}

impl SpanNode {
    /// This span's own row, every row of its table, and the same of the
    /// spans inside it, depth first. Boxed because it recurses.
    pub(crate) fn rows(&self) -> Box<dyn Iterator<Item = &Vec<String>> + '_> {
        Box::new(
            std::iter::once(&self.row)
                .chain(&self.events.rows)
                .chain(self.children.iter().flat_map(SpanNode::rows)),
        )
    }
}

#[derive(Debug, Clone)]
struct CachedData {
    data: Data,
    hash: u64,
}

/// How many renderings are kept. Small enough that walking the whole of it is
/// nothing beside rendering even once, so the cache is a list and no more.
const CACHE_SIZE: usize = 32;

/// The renderings we can hand back instead of doing again.
///
/// Held most recently read first, and among the entries never read again, most
/// recently inserted first -- so the entry to drop when the cache is full is
/// always the last one.
#[derive(Debug, Default)]
pub struct Cache {
    entries: Vec<CachedData>,
}

impl Cache {
    pub const fn new() -> Cache {
        Cache {
            entries: Vec::new(),
        }
    }

    /// The rendering made from this hash, if it is still here. Reading one
    /// moves it to the front, which is what keeps the last entry the one
    /// nothing has wanted for longest.
    fn get(&mut self, hash: u64) -> Option<Data> {
        let found = self.entries.iter().position(|e| e.hash == hash)?;
        let entry = self.entries.remove(found);
        let data = entry.data.clone();
        self.entries.insert(0, entry);
        Some(data)
    }

    /// Keep a rendering, dropping the least recently read one if there is no
    /// room for it. Nothing checks whether it is here already: [`Cache::render`]
    /// only inserts what it has just missed on.
    fn insert(&mut self, data: CachedData) {
        if self.entries.len() >= CACHE_SIZE {
            self.entries.truncate(CACHE_SIZE - 1);
        }
        self.entries.insert(0, data);
    }

    /// What the main panel should draw for this model and state: the rendering
    /// already done for the pair, or a fresh one, which is kept for next time.
    ///
    /// An empty model is [`DataKind::None`] and is not cached: there is
    /// nothing to draw and nothing much to do again.
    pub fn render(&mut self, model: &Model, state: &State) -> Data {
        if model.events().is_empty() {
            return Data::default();
        }

        let hash = hash(model, state);
        if let Some(data) = self.get(hash) {
            return data;
        }

        let data = render(model, state);
        self.insert(CachedData {
            data: data.clone(),
            hash,
        });
        data
    }
}

/// The one hash of the two things a rendering is made from, so that a cached
/// one can be told to be out of date by the pair having moved on -- the model
/// as input is read, the state as commands change what is shown.
fn hash(model: &Model, state: &State) -> u64 {
    let mut hasher = DefaultHasher::new();
    model.hash(&mut hasher);
    state.hash(&mut hasher);
    hasher.finish()
}

#[derive(Debug, Clone)]
pub struct Table {
    pub rows: Vec<Vec<String>>,
    /// Where the search term is in each row, as the index of a column and the
    /// characters of its cell the term covers. A row for each of `rows`, or
    /// none at all for a table which marks nothing.
    pub found: Vec<Vec<(usize, Range<usize>)>>,
}

/// Draw a model as the state says to: the columns it asks for, in the order it
/// sorts by, holding the events its filter and its search term leave -- as one
/// table, or as a table for each span.
///
/// Everything goes through [`Cache::render`], which is where an empty model is
/// turned away -- a model with no events at all is [`DataKind::None`] rather
/// than a table with no rows, since there is nothing yet to put headings over.
fn render(model: &Model, state: &State) -> Data {
    let columns = shown_columns(state);
    let kind = match state.view {
        ViewMode::Events => DataKind::Table(Arc::new(table(
            model,
            state,
            &columns,
            false,
            model.events(),
        ))),
        ViewMode::Spans => DataKind::Tree(Arc::new(span_tree(model, state, &columns))),
    };

    Data {
        headers: columns.iter().map(|c| heading(c, state)).collect(),
        kind,
    }
}

/// The columns drawn in the main panel's table, or under its tree. The spans
/// view leaves out the `span` column wherever it is in the list: the tree
/// down the left is that column, and every event under a span would have
/// the one name in it.
fn shown_columns(state: &State) -> Vec<Column> {
    match state.view {
        ViewMode::Events => state.columns.clone(),
        ViewMode::Spans => state
            .columns
            .iter()
            .filter(|c| **c != Column::Span)
            .cloned()
            .collect(),
    }
}

/// Every span in the window, each with a table of its own events which are
/// on show.
///
/// Every table is sorted as the state says, on its own, and so is every list
/// of sibling spans; see [`span_nodes`].
fn span_tree(model: &Model, state: &State, columns: &[Column]) -> Tree {
    let window = state.filter.as_ref().and_then(Predicate::span_window);
    let children = match &window {
        // A path is ids, so it is one span's at most.
        Some(path) => windows(model, model.root_spans(), path)
            .into_iter()
            .flat_map(|id| span_nodes(model, state, columns, model.span(id).children()))
            .collect(),
        None => span_nodes(model, state, columns, model.root_spans()),
    };
    let unspanned = model.events().iter().filter(|e| e.span.is_none());
    let times = || model.events().iter().filter_map(|e| e.time);
    Tree {
        heading: heading(&Column::Span, state),
        window,
        // It has no fields, and its time is every event's.
        root: SpanNode {
            id: None,
            name: ROOT_NAME.to_owned(),
            path: String::new(),
            row: span_row(
                times().min(),
                times().max(),
                columns.iter().map(|_| None).collect(),
                columns,
            ),
            found: Vec::new(),
            name_found: Vec::new(),
            events: table(model, state, columns, true, unspanned),
            children,
        },
    }
}

/// The spans among `spans`, or inside them, whose path is `path`: only those
/// the path goes through are looked inside.
fn windows(model: &Model, spans: &[SpanId], path: &str) -> Vec<SpanId> {
    spans
        .iter()
        .flat_map(|&id| {
            let span_path = &model.span(id).path;
            match path.strip_prefix(span_path.as_str()) {
                Some("") => vec![id],
                Some(rest) if rest.starts_with(SPAN_SEPARATOR) => {
                    windows(model, model.span(id).children(), path)
                }
                _ => Vec::new(),
            }
        })
        .collect()
}

/// The nodes for a list of sibling spans. A span the filter left no event in
/// is kept, with an empty table: the tree is the shape of the trace, which
/// the filter narrows the events of rather than the spans.
///
/// Unless the filter asks about a field, which spans carry as events do: then
/// a span is kept where it passes the filter itself, or holds something which
/// does -- an event, or a span which is kept -- so that the spans a field is
/// found in are drawn with what is inside them, and the spans around an
/// event it is found in are drawn for the event to be inside. What is inside
/// a span reads the span's fields as its own; see
/// [`Subject`](crate::data::filter).
///
/// A search leaves out a span in the same way: one is kept where the term is
/// in it, or in something inside it.
///
/// The siblings are sorted as events are, by what each span has of its own
/// for the sort columns, `span` being its name. A column no span has a value
/// for -- the level, the message -- tells no two apart and is passed over,
/// so siblings it would have sorted keep the order they started in.
fn span_nodes(model: &Model, state: &State, columns: &[Column], spans: &[SpanId]) -> Vec<SpanNode> {
    let (to_read, sort) = columns_to_read(columns, &state.sort);
    let mut spans: Vec<(SpanId, Vec<Option<ColumnValue>>)> = spans
        .iter()
        .map(|&id| {
            let span = model.span(id);
            (id, to_read.iter().map(|c| c.span_value(span)).collect())
        })
        .collect();
    spans.sort_by(|(_, a), (_, b)| compare_rows(a, b, &sort));
    let pruned = state.filter.as_ref().filter(|f| asks_about_a_field(f));

    spans
        .into_iter()
        .filter_map(|(id, values)| {
            let span = model.span(id);
            let events = table(
                model,
                state,
                columns,
                true,
                span.events().iter().map(|&e| model.event(e)),
            );
            let children = span_nodes(model, state, columns, span.children());
            let (searched, found) = span_found(span, state);
            if events.rows.is_empty()
                && children.is_empty()
                && (!searched || pruned.is_some_and(|f| !span_matches(model, span, f)))
            {
                return None;
            }
            let name_found = found
                .iter()
                .filter(|f| f.column == Column::Span)
                .map(|f| f.position..f.position + f.length)
                .collect();
            Some(SpanNode {
                id: Some(id),
                name: span.name.clone(),
                path: span.path.clone(),
                row: span_row(span.first_time(), span.last_time(), values, columns),
                found: found_cells(found, columns),
                name_found,
                events,
                children,
            })
        })
        .collect()
}

/// Whether a filter asks about a field anywhere in it.
fn asks_about_a_field(predicate: &Predicate) -> bool {
    match predicate {
        Predicate::Atom(atom) => matches!(atom, Atom::Column(Column::Field(_))),
        Predicate::Not(predicate) => asks_about_a_field(predicate),
        Predicate::Binary(lhs, _, rhs) => asks_about_a_field(lhs) || asks_about_a_field(rhs),
    }
}

/// A span's row: its values as text, as an event's are, except its time,
/// which is the stretch from its first event to its last rather than the
/// first alone, which is what it sorts by.
fn span_row(
    first: Option<Timestamp>,
    last: Option<Timestamp>,
    values: Vec<Option<ColumnValue>>,
    columns: &[Column],
) -> Vec<String> {
    let mut row = stringify_row(values, columns);
    if let (Some(first), Some(last)) = (first, last) {
        for (cell, column) in row.iter_mut().zip(columns) {
            if *column == Column::Time {
                *cell = time_range(first, last);
            }
        }
    }
    row
}

/// Two times as one, `09:00:00.001200-001350`: the second leaves off the
/// hours, minutes and seconds it shares with the first, so what is left is
/// what changed. A span whose events all came at once has the one time.
fn time_range(first: Timestamp, last: Timestamp) -> String {
    let text = |t| Column::Time.stringify(ColumnValue::Timestamp(t));
    let date = |t| Column::Date.stringify(ColumnValue::Timestamp(t));
    let (first_text, last_text) = (text(first), text(last));
    if first == last {
        return first_text;
    }

    // Where each part of `HH:MM:SS.ffffff` starts. A span running into
    // another day keeps the whole of its last time, which could otherwise
    // read as the same time, or an earlier one.
    let start = if date(first) == date(last) {
        [0, 3, 6, 9]
            .into_iter()
            .take_while(|&i| first_text[..i] == last_text[..i])
            .last()
            .unwrap_or(0)
    } else {
        0
    };
    format!("{first_text}-{}", &last_text[start..])
}

/// A table of those of `events` the state leaves, in the order it sorts by.
/// Rows no sort column separates keep the order `events` is in. `nested`
/// says whether they are drawn inside their spans; see [`shown`].
fn table<'a>(
    model: &Model,
    state: &State,
    columns: &[Column],
    nested: bool,
    events: impl IntoIterator<Item = &'a Event>,
) -> Table {
    let (to_read, sort) = columns_to_read(columns, &state.sort);
    let mut rows: Vec<(Vec<Option<ColumnValue>>, Vec<Found>)> = events
        .into_iter()
        .filter_map(|e| {
            let found = shown(model, e, nested, state)?;
            Some((to_read.iter().map(|c| c.value(e, model)).collect(), found))
        })
        .collect();
    rows.sort_by(|(a, _), (b, _)| compare_rows(a, b, &sort));

    let (rows, found) = rows
        .into_iter()
        .map(|(values, found)| (stringify_row(values, columns), found_cells(found, columns)))
        .unzip();

    Table { rows, found }
}

/// Where in a row's cells the search and highlighted terms were found.
///
/// A place in a column which is not on show has no cell to be drawn in, and
/// is dropped: the term was found there, which is why the row is shown, but
/// there is nothing on the screen to mark.
fn found_cells(found: Vec<Found>, columns: &[Column]) -> Vec<(usize, Range<usize>)> {
    found
        .into_iter()
        .filter_map(|f| {
            let column = columns.iter().position(|c| *c == f.column)?;
            Some((column, f.position..f.position + f.length))
        })
        .collect()
}

/// The heading over a column.
///
/// A column which is sorted by carries an arrow saying which way, so that an
/// order set by a column off to the side of the table -- or one which is not
/// in it at all -- can still be read off the screen.
fn heading(column: &Column, state: &State) -> String {
    match state.sort.iter().find(|(c, _)| c == column) {
        Some((_, order)) => format!("{column} {}", order.indicator()),
        None => column.to_string(),
    }
}

/// The columns to read a value for, and which of them to sort by.
///
/// Sorting reads a column's value, which does not need the column to be on
/// show: the displayed columns come first, followed by any sort column which
/// is not one of them, and the sort is given as indices into that list. The
/// extra values are dropped again by [`stringify_row`], once the rows are in
/// order.
fn columns_to_read(
    columns: &[Column],
    sort: &[(Column, Order)],
) -> (Vec<Column>, Vec<(usize, Order)>) {
    let mut columns = columns.to_vec();
    let sort = sort
        .iter()
        .map(|(c, order)| match columns.iter().position(|cc| cc == c) {
            Some(i) => (i, *order),
            None => {
                columns.push(c.clone());
                (columns.len() - 1, *order)
            }
        })
        .collect();

    (columns, sort)
}

/// Which of two rows is drawn first, by the first sort column which tells them
/// apart. Rows no sort column separates keep the order they were read in.
fn compare_rows(
    a: &[Option<ColumnValue>],
    b: &[Option<ColumnValue>],
    sort: &[(usize, Order)],
) -> Ordering {
    for &(column, order) in sort {
        let Some(ordering) = compare_values(&a[column], &b[column]) else {
            continue;
        };

        // A descending column reverses the whole comparison, missing values
        // included: they sort first one way round and last the other, rather
        // than staying pinned to one end of the table.
        return match order {
            Order::Ascending => ordering,
            Order::Descending => ordering.reverse(),
        };
    }

    Ordering::Equal
}

/// How one column's values compare, or `None` when they say nothing about
/// which row comes first -- equal values, or a column neither row has -- and
/// the next sort column is asked instead.
fn compare_values(a: &Option<ColumnValue>, b: &Option<ColumnValue>) -> Option<Ordering> {
    match (a, b) {
        (None, None) => None,
        (None, Some(_)) => Some(Ordering::Less),
        (Some(_), None) => Some(Ordering::Greater),
        (Some(a), Some(b)) => a.partial_cmp(b).filter(|o| o.is_ne()),
    }
}

/// One row's values as the text they are drawn with.
///
/// `zip` stops at the displayed columns, dropping the value of a column which
/// was only computed to sort by; a column the event has nothing in is drawn
/// empty rather than left out, or the row would not line up with the headings.
fn stringify_row(values: Vec<Option<ColumnValue>>, columns: &[Column]) -> Vec<String> {
    values
        .into_iter()
        .zip(columns)
        .map(|(v, c)| v.map(|v| c.stringify(v)).unwrap_or_default())
        .collect()
}

/// Reading an event's value for a column, and writing it as the text a cell
/// is drawn with.
///
/// The type itself belongs to the commands which name it. What a column is
/// worth stays in `data`: a table is drawn from it, and [`filter`] compares
/// and searches it.
///
/// [`filter`]: crate::data::filter
impl Column {
    pub(super) fn value(&self, event: &Event, model: &Model) -> Option<ColumnValue> {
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
            Column::Filename => event
                .file
                .map(|f| ColumnValue::String(model.file(f).name.to_owned())),
            // A line is a number rather than its text so that it orders and
            // compares as one: line 9 comes before line 10, and `line > 100`
            // means what it says.
            Column::Line => event.line_number.map(|n| ColumnValue::Number(n.into())),
            // Where the event was logged, as a compiler writes it: the file
            // on its own when the formatter emitted no line number, and
            // nothing at all when it emitted no file -- a line number with no
            // file to put it in is no location.
            Column::Location => event.file.map(|f| {
                let name = &model.file(f).name;
                ColumnValue::String(match event.line_number {
                    Some(line) => format!("{name}:{line}"),
                    None => name.to_owned(),
                })
            }),
            // The thread itself, for the comparisons which read whichever
            // half of it they are asked about; see `ColumnValue::compare`. An
            // event whose thread has neither half -- an id the formatter
            // spelled in a way `parse_thread_id` does not read, and no name
            // -- has nothing here, so `thread` is true exactly when one of
            // the two columns below is.
            Column::Thread => event
                .thread
                .as_ref()
                .filter(|t| t.id.is_some() || t.name.is_some())
                .cloned()
                .map(ColumnValue::Thread),
            Column::ThreadName => event
                .thread
                .as_ref()
                .and_then(|t| t.name.clone())
                .map(ColumnValue::String),
            // A thread with a name but no id has nothing here, and one with an
            // id the formatter spelled in some way `ThreadId(..)` does not
            // cover has nothing either; see `parse_thread_id`.
            Column::ThreadId => event
                .thread
                .as_ref()
                .and_then(|t| t.id)
                .map(|id| ColumnValue::Number(id as f64)),
            // Whatever the log line put under that name, as whichever kind of
            // value it turned out to be: a number compares and orders as one,
            // and everything else is read as the text it is drawn with.
            Column::Field(name) => event.field(name).map(field_value),
        }
    }

    /// A span's value for a column, where it has one of its own: its name,
    /// its fields, and the time of its first event for when it started --
    /// tracing's JSON records no opening, so that is as near as there is.
    pub(super) fn span_value(&self, span: &Span) -> Option<ColumnValue> {
        match self {
            Column::Date | Column::Time => span.first_time().map(ColumnValue::Timestamp),
            Column::Span => Some(ColumnValue::String(span.name.clone())),
            Column::Field(name) => span.field(name).map(field_value),
            _ => None,
        }
    }

    /// The text a value of this column is drawn as: the value's own, except
    /// that a timestamp is a date in the `date` column.
    pub(super) fn stringify(&self, value: ColumnValue) -> String {
        match (self, value) {
            (Column::Date, ColumnValue::Timestamp(t)) => t.strftime("%F").to_string(),
            (_, value) => value.text(),
        }
    }
}

/// What a field holds, as a column value.
///
/// A free function rather than only the `Column::Field` arm above, because
/// [`filter`](crate::data::filter) reads the fields of an event without a
/// `Column` to name each of them: a search covers every field there is, and
/// building a column for each would mean a `String` per field per event.
pub(super) fn field_value(value: &Value) -> ColumnValue {
    match value {
        Value::Int(i) => ColumnValue::Number(*i as f64),
        Value::Float(x) => ColumnValue::Number(*x),
        Value::String(s) => ColumnValue::String(s.clone()),
        value => ColumnValue::String(value.to_string()),
    }
}

#[derive(PartialEq, PartialOrd)]
pub(super) enum ColumnValue {
    Timestamp(Timestamp),
    String(String),
    Level(Level),
    Number(f64),
    Thread(Thread),
}

impl ColumnValue {
    /// The text the value is drawn as, a timestamp as the time of day.
    ///
    /// Read off the value rather than the column, so that a field, which is
    /// whichever kind the log line made it, reads as what it was given.
    pub(super) fn text(self) -> String {
        match self {
            ColumnValue::Timestamp(t) => t.strftime("%T.%6f").to_string(),
            ColumnValue::String(s) => s,
            ColumnValue::Level(l) => l.to_string(),
            // Written back as a whole number, which is what every column
            // holding one has: `Display` for `f64` prints `20f64` as `20`,
            // not `20.0`.
            ColumnValue::Number(n) => n.to_string(),
            // A thread is drawn by its name, which is what a person reading
            // the log knows it as; the id is what is left when there is no
            // name. `Column::value` keeps no thread which has neither half.
            ColumnValue::Thread(t) => t.label().unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::ViewMode;

    /// An event with no time and no target, for the tests about what a column
    /// with nothing in it does to an order or a search.
    const MINIMAL: &str = r#"{"level":"INFO","fields":{"message":"minimal"}}"#;

    // Three events whose time order, level order and message order all differ,
    // so a test can tell which column a table was sorted by.
    const FIRST_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"c"}}"#;
    const SECOND_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"ERROR","fields":{"message":"a"}}"#;
    const THIRD_READ: &str =
        r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"DEBUG","fields":{"message":"b"}}"#;

    /// The table a state renders to, through a cache of its own -- these tests
    /// are about the rendering rather than about what is kept.
    fn rendered(model: &Model, columns: &[Column], sort: &[(Column, Order)]) -> Data {
        let state = State {
            columns: columns.to_vec(),
            sort: sort.to_vec(),
            filter: None,
            sort_filters: Vec::new(),
            search: None,
            highlight: None,
            group: Vec::new(),
            view: ViewMode::Events,
        };
        Cache::new().render(model, &state)
    }

    impl Data {
        /// The table this is, for the tests which only render tables.
        fn table(&self) -> &Table {
            match &self.kind {
                DataKind::Table(table) => table,
                other => panic!("not a table: {other:?}"),
            }
        }
    }

    /// The one column a table holds, row by row.
    fn column(data: &Data) -> Vec<&str> {
        data.table()
            .rows
            .iter()
            .map(|row| {
                assert_eq!(
                    row.len(),
                    data.headers.len(),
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[(Column::Level, Order::Ascending)],
        );

        assert_eq!(data.headers, ["message"]);
        assert_eq!(column(&data), ["b", "c", "a"]);
    }

    #[test]
    fn events_are_sorted_by_a_column_which_is_displayed() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[(Column::Message, Order::Ascending)],
        );
        assert_eq!(column(&data), ["a", "b", "c"]);
    }

    #[test]
    fn a_later_sort_column_breaks_the_tie_the_first_leaves() {
        // Both events are at the same level, so the order is the one the time
        // gives -- and neither column is on show.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
            ],
        );

        // `MINIMAL` has no timestamp, and a missing value sorts first.
        assert_eq!(column(&data), ["b", "minimal", "c", "a"]);
    }

    #[test]
    fn an_empty_sort_leaves_the_events_in_the_order_they_were_read() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(&model, &[Column::Message], &[]);
        assert_eq!(column(&data), ["c", "a", "b"]);
    }

    #[test]
    fn a_column_sorted_by_twice_over_is_only_one_column_of_values() {
        // The sort columns are looked up in the displayed ones first, so a
        // column on show is not computed again to sort by -- and a column
        // sorted by does not widen the table.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message, Column::Level],
            &[
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
            ],
        );

        // `level` is sorted by, so its heading carries the arrow.
        assert_eq!(data.headers, ["message", "level ▲"]);
        assert_eq!(data.table().rows[0], ["b", "debug"]);
        assert!(data.table().rows.iter().all(|row| row.len() == 2));
    }

    #[test]
    fn a_descending_column_reads_the_other_way() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[(Column::Level, Order::Descending)],
        );

        assert_eq!(column(&data), ["a", "c", "b"]);
    }

    #[test]
    fn a_missing_value_moves_to_the_other_end_of_a_descending_column() {
        // A missing value sorts first ascending, so it has to sort last
        // descending: pinning it to one end would make the two orders
        // something other than each other's reverse.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[
                (Column::Level, Order::Descending),
                (Column::Message, Order::Ascending),
            ],
        );

        assert_eq!(column(&data), ["a", "c", "b"]);
    }

    #[test]
    fn a_sorted_column_heading_says_which_way_it_reads() {
        let model = Model::from_lines([FIRST_READ]);
        let data = rendered(
            &model,
            &[Column::Message, Column::Level, Column::Target],
            &[
                (Column::Level, Order::Descending),
                (Column::Message, Order::Ascending),
            ],
        );

        assert_eq!(data.headers, ["message ▲", "level ▼", "target"]);
    }

    #[test]
    fn sorting_by_date_does_not_render_it() {
        // `date` and `time` read the same value, so sorting by one of them
        // orders the table without putting the other's text in it.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let data = rendered(
            &model,
            &[Column::Message],
            &[(Column::Date, Order::Ascending)],
        );
        assert_eq!(column(&data), ["a", "b", "c"]);
    }

    /// Two events from different files, lines and threads, for the columns
    /// which read none of the fields the constants above carry.
    const IN_FILE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"INFO","fields":{"message":"a"},"filename":"src/main.rs","line_number":9,"threadName":"worker","threadId":"ThreadId(2)"}"#;
    const IN_OTHER_FILE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"INFO","fields":{"message":"b"},"filename":"src/lib.rs","line_number":100,"threadName":"main","threadId":"ThreadId(1)"}"#;

    #[test]
    fn the_source_and_thread_columns_are_drawn_from_the_event() {
        let model = Model::from_lines([IN_FILE]);
        let data = rendered(
            &model,
            &[
                Column::Filename,
                Column::Line,
                Column::ThreadName,
                Column::ThreadId,
            ],
            &[],
        );

        assert_eq!(
            data.headers,
            ["filename", "line", "thread_name", "thread_id"]
        );
        // The whole path as the formatter emitted it, and the numbers without
        // a decimal point although they are carried as floats.
        assert_eq!(data.table().rows, [["src/main.rs", "9", "worker", "2"]]);
    }

    #[test]
    fn the_source_and_thread_columns_are_empty_when_the_event_has_none() {
        // The formatter gates each of these behind a builder flag, so an
        // event without them is the usual case rather than a broken one.
        let model = Model::from_lines([MINIMAL]);
        let data = rendered(
            &model,
            &[
                Column::Filename,
                Column::Line,
                Column::ThreadName,
                Column::ThreadId,
            ],
            &[],
        );

        assert_eq!(data.table().rows, [["", "", "", ""]]);
    }

    /// One event carrying a field of every kind there is to draw.
    const FIELDS: &str = r#"{"level":"INFO","fields":{"message":"a","count":3,"ratio":1.5,"route":"/api","ok":null,"tags":["x","y"],"peer":{"host":"h","port":80}}}"#;

    #[test]
    fn a_field_column_is_headed_and_drawn_as_it_was_asked_for() {
        let model = Model::from_lines([FIELDS, MINIMAL]);
        let data = rendered(
            &model,
            &[
                Column::Field("count".to_owned()),
                Column::Field("route".to_owned()),
                Column::Field("nonesuch".to_owned()),
            ],
            &[],
        );

        // The heading is the column as it was typed, since that is the only
        // name it has.
        assert_eq!(
            data.headers,
            ["field(count)", "field(route)", "field(nonesuch)"]
        );
        // A field no event carries is an empty cell, the way any other
        // column with nothing in it is.
        assert_eq!(data.table().rows, [["3", "/api", ""], ["", "", ""]]);
    }

    #[test]
    fn a_field_is_drawn_as_whichever_kind_of_value_it_holds() {
        let model = Model::from_lines([FIELDS]);
        let data = rendered(
            &model,
            &[
                Column::Field("ratio".to_owned()),
                Column::Field("ok".to_owned()),
                Column::Field("tags".to_owned()),
                Column::Field("peer".to_owned()),
                // The message is a field like any other, so it is reachable
                // both ways.
                Column::Field("message".to_owned()),
            ],
            &[],
        );

        // A null is a value which is there, so it is drawn rather than left
        // blank; a list and an object keep their brackets, since without them
        // there is no telling either from a string.
        assert_eq!(
            data.table().rows,
            [["1.5", "null", "[x, y]", "{host: h, port: 80}", "a"]]
        );
    }

    #[test]
    fn a_numeric_field_orders_as_a_number() {
        // The reason a number is kept as one: as text, `10` sorts before `3`.
        const TEN: &str = r#"{"level":"INFO","fields":{"message":"b","count":10}}"#;
        let model = Model::from_lines([TEN, FIELDS]);
        let count = Column::Field("count".to_owned());
        let data = rendered(
            &model,
            std::slice::from_ref(&count),
            &[(count.clone(), Order::Ascending)],
        );
        assert_eq!(column(&data), ["3", "10"]);
    }

    #[test]
    fn a_location_is_the_file_and_the_line_the_way_a_compiler_writes_one() {
        const NO_LINE: &str =
            r#"{"level":"INFO","fields":{"message":"b"},"filename":"src/lib.rs"}"#;
        // A line number with no file to put it in is no location at all.
        const NO_FILE: &str = r#"{"level":"INFO","fields":{"message":"c"},"line_number":20}"#;
        let model = Model::from_lines([IN_FILE, NO_LINE, NO_FILE, MINIMAL]);
        let data = rendered(&model, &[Column::Location], &[]);

        assert_eq!(
            data.table().rows,
            [["src/main.rs:9"], ["src/lib.rs"], [""], [""]]
        );
    }

    #[test]
    fn a_thread_is_drawn_by_its_name_and_by_its_id_when_it_has_none() {
        // The name is what a person reading the log knows the thread as, so
        // it wins over the id when the formatter emitted both.
        const NAMELESS: &str =
            r#"{"level":"INFO","fields":{"message":"a"},"threadId":"ThreadId(7)"}"#;
        let model = Model::from_lines([IN_FILE, NAMELESS, MINIMAL]);
        let data = rendered(&model, &[Column::Thread], &[]);

        // The event with no thread at all leaves the cell empty.
        assert_eq!(data.table().rows, [["worker"], ["7"], [""]]);
    }

    #[test]
    fn a_thread_the_formatter_named_in_no_way_we_read_is_no_thread() {
        // The id is there but is not spelled `ThreadId(n)`, and there is no
        // name, so neither half of the thread is known: `thread` is empty,
        // which is what makes it true exactly when one of the two halves is.
        const ODD_ID: &str = r#"{"level":"INFO","fields":{"message":"a"},"threadId":"worker-3"}"#;
        let model = Model::from_lines([ODD_ID]);
        let data = rendered(
            &model,
            &[Column::Thread, Column::ThreadName, Column::ThreadId],
            &[],
        );

        assert_eq!(data.table().rows, [["", "", ""]]);
    }

    #[test]
    fn threads_sort_by_id_and_then_by_name() {
        // Two ids order as numbers, and a thread with no id sorts before
        // every thread which has one rather than by its name against theirs.
        const NAMED_ONLY: &str = r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"c"},"threadName":"aaa"}"#;
        let model = Model::from_lines([IN_FILE, IN_OTHER_FILE, NAMED_ONLY]);
        let data = rendered(
            &model,
            &[Column::Thread],
            &[(Column::Thread, Order::Ascending)],
        );
        assert_eq!(column(&data), ["aaa", "main", "worker"]);
    }

    #[test]
    fn a_line_orders_as_a_number_not_as_its_text() {
        // The case the number is for: as text, `100` sorts before `9`.
        let model = Model::from_lines([IN_OTHER_FILE, IN_FILE]);
        let data = rendered(&model, &[Column::Line], &[(Column::Line, Order::Ascending)]);
        assert_eq!(column(&data), ["9", "100"]);
    }

    #[test]
    fn the_hash_of_a_model_and_a_state_follows_both_of_them() {
        let two = Model::from_lines([FIRST_READ, SECOND_READ]);
        let state = State::default();
        let before = hash(&two, &state);

        // The same pair again, built from scratch: the interning tables the
        // model's hash leaves out are rebuilt in the same order, so nothing
        // about a second reading of the same lines can differ.
        assert_eq!(
            before,
            hash(
                &Model::from_lines([FIRST_READ, SECOND_READ]),
                &State::default()
            )
        );

        // A different model, same state.
        assert_ne!(before, hash(&Model::from_lines([FIRST_READ]), &state));

        // Same model, a state which shows the same events in another order --
        // the part of the state which a table is made from.
        let sorted = State {
            sort: vec![(Column::Message, Order::Descending)],
            ..State::default()
        };
        assert_ne!(before, hash(&two, &sorted));
    }

    /// A cache of entries which hold nothing, for the tests about which entry
    /// goes when there is no room: only the hashes matter there.
    fn cache(hashes: &[u64]) -> Cache {
        let mut cache = Cache::new();
        // Inserting puts each at the front, so the list is built newest first
        // by handing them over oldest first.
        for hash in hashes {
            cache.insert(CachedData {
                data: Data::default(),
                hash: *hash,
            });
        }
        cache
    }

    fn hashes(cache: &Cache) -> Vec<u64> {
        cache.entries.iter().map(|e| e.hash).collect()
    }

    #[test]
    fn a_rendering_is_kept_under_the_hash_of_what_it_was_made_from() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ]);
        let state = State::default();
        let mut cache = Cache::new();
        let rendered = cache.render(&model, &state);

        let found = cache
            .get(hash(&model, &state))
            .expect("the rendering was not kept");
        assert_eq!(rendered.headers, found.headers);
        assert_eq!(rendered.table().rows, found.table().rows);
    }

    #[test]
    fn a_read_moves_an_entry_to_the_front() {
        let mut cache = cache(&[1, 2, 3]);
        assert_eq!(hashes(&cache), vec![3, 2, 1]);

        assert!(cache.get(1).is_some());
        assert_eq!(hashes(&cache), vec![1, 3, 2]);
    }

    #[test]
    fn a_miss_leaves_the_order_alone() {
        let mut cache = cache(&[1, 2, 3]);
        assert!(cache.get(4).is_none());
        assert_eq!(hashes(&cache), vec![3, 2, 1]);
    }

    #[test]
    fn a_full_cache_drops_the_entry_read_longest_ago() {
        let mut cache = cache(&(0..CACHE_SIZE as u64).collect::<Vec<_>>());
        assert_eq!(cache.entries.len(), CACHE_SIZE);

        // 0 is the oldest, and so the next to go -- until it is read, which
        // makes 1 the one nothing has wanted for longest.
        assert!(cache.get(0).is_some());
        cache.insert(CachedData {
            data: Data::default(),
            hash: 99,
        });

        assert_eq!(cache.entries.len(), CACHE_SIZE);
        assert!(cache.get(1).is_none(), "the read entry went instead");
        assert!(cache.get(0).is_some());
    }

    #[test]
    fn an_empty_model_is_not_kept() {
        // Nothing was drawn, so there is nothing to hand back next time -- and
        // an entry here would sit in the way of the events still to arrive.
        let model = Model::new();
        let mut cache = Cache::new();
        assert!(matches!(
            cache.render(&model, &State::default()).kind,
            DataKind::None
        ));
        assert!(cache.entries.is_empty());
    }

    /// The table a search renders to, showing `columns` in message order.
    fn searched(model: &Model, columns: &[Column], term: &str) -> Data {
        let state = State {
            columns: columns.to_vec(),
            sort: vec![(Column::Message, Order::Ascending)],
            filter: None,
            sort_filters: Vec::new(),
            highlight: None,
            group: Vec::new(),
            view: ViewMode::Events,
            search: Some(term.to_owned()),
        };
        Cache::new().render(model, &state)
    }

    #[test]
    fn where_the_term_was_found_moves_with_its_row() {
        // Read in one order and drawn in another, so a mark left where its
        // event was read would land on the wrong row.
        const LATER: &str = r#"{"level":"INFO","fields":{"message":"z ab ab"}}"#;
        const EARLIER: &str = r#"{"level":"INFO","fields":{"message":"ab"}}"#;
        let model = Model::from_lines([LATER, EARLIER]);
        let data = searched(&model, &[Column::Level, Column::Message], "ab");

        assert_eq!(data.table().rows[0][1], "ab");
        assert_eq!(
            data.table().found,
            [vec![(1, 0..2)], vec![(1, 2..4), (1, 5..7)]]
        );
    }

    #[test]
    fn where_the_term_was_found_is_counted_in_characters() {
        // A cell is drawn a character to a column, so a byte offset would put
        // the mark after an accent somewhere to the right of the term.
        const ACCENTED: &str = r#"{"level":"INFO","fields":{"message":"déjà vu"}}"#;
        let model = Model::from_lines([ACCENTED]);
        let data = searched(&model, &[Column::Message], "vu");

        assert_eq!(data.table().found, [vec![(0, 5..7)]]);
    }

    #[test]
    fn a_highlighted_term_is_marked_without_leaving_any_row_out() {
        // Marked as a search term is, and beside it -- the two are different
        // lengths, so each place has to carry its own.
        const HAS_BOTH: &str = r#"{"level":"INFO","fields":{"message":"ab cde"}}"#;
        const HAS_ONE: &str = r#"{"level":"INFO","fields":{"message":"ab"}}"#;
        let model = Model::from_lines([HAS_BOTH, HAS_ONE]);
        let highlighted = |search: Option<&str>| {
            let state = State {
                columns: vec![Column::Message],
                sort: vec![(Column::Message, Order::Ascending)],
                highlight: Some("cde".to_owned()),
                search: search.map(str::to_owned),
                ..State::default()
            };
            Cache::new().render(&model, &state)
        };

        let data = highlighted(None);
        assert_eq!(column(&data), ["ab", "ab cde"]);
        assert_eq!(data.table().found, [vec![], vec![(0, 3..6)]]);

        let data = highlighted(Some("ab"));
        assert_eq!(column(&data), ["ab", "ab cde"]);
        assert_eq!(
            data.table().found,
            [vec![(0, 0..2)], vec![(0, 0..2), (0, 3..6)]]
        );

        // The search still narrows the table, and the highlight does not
        // widen it again.
        let data = highlighted(Some("cde"));
        assert_eq!(column(&data), ["ab cde"]);
    }

    /// An event with a message at a time, in the spans named root first, each
    /// carrying the one field `id`.
    fn spanned(micros: u32, message: &str, spans: &[(&str, u32)]) -> String {
        let spans: Vec<String> = spans
            .iter()
            .map(|(name, id)| format!(r#"{{"name":"{name}","id":{id}}}"#))
            .collect();
        format!(
            r#"{{"timestamp":"2026-08-24T07:04:38.{micros:06}Z","level":"INFO","fields":{{"message":"{message}"}},"spans":[{}]}}"#,
            spans.join(",")
        )
    }

    /// The spans view of a model, sorted by message where the test says to.
    fn spans_view(model: &Model, state: State) -> Arc<Tree> {
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            ..state
        };
        let data = Cache::new().render(model, &state);
        // The one row of headings over every span's table, as over the
        // events view's table.
        assert!(data.headers[0].starts_with("message"), "{:?}", data.headers);
        match data.kind {
            DataKind::Tree(tree) => tree,
            other => panic!("not a tree: {other:?}"),
        }
    }

    /// A node written out as its name, its own events' messages and its
    /// children, for comparing a whole tree at once.
    fn outline(node: &SpanNode) -> String {
        let events: Vec<&str> = node.events.rows.iter().map(|r| r[0].as_str()).collect();
        let children: Vec<String> = node.children.iter().map(outline).collect();
        format!("{}{:?}[{}]", node.name, events, children.join(", "))
    }

    fn outlines(tree: &Tree) -> Vec<String> {
        tree.root.children.iter().map(outline).collect()
    }

    #[test]
    fn the_spans_view_is_a_tree_of_spans_in_the_order_they_started() {
        // `later` is read first but starts second, and its child `inner`
        // holds an event which starts `later` earlier than its own does --
        // the tree follows the start times, not the order of reading.
        let model = Model::from_lines([
            spanned(5, "l1", &[("later", 1)]),
            spanned(3, "e1", &[("earlier", 1)]),
            spanned(4, "i1", &[("later", 1), ("inner", 1)]),
            spanned(1, "u1", &[]),
        ]);
        let tree = spans_view(&model, State::default());

        assert_eq!(
            outlines(&tree),
            [r#"earlier["e1"][]"#, r#"later["l1"][inner["i1"][]]"#]
        );
        // The event outside every span is the root's, which has no fields.
        assert_eq!(
            outline(&tree.root),
            format!("<root>[\"u1\"][{}]", outlines(&tree).join(", "))
        );
        assert_eq!(tree.root.row, [""]);
    }

    #[test]
    fn a_span_fills_the_columns_it_has_a_value_for() {
        // Its time runs from its first event, which is its child's here: a
        // span with no event of its own still started somewhere. The message is
        // an event's alone, so it is left empty rather than borrowed. The
        // `span` column is the tree's, so is not a column here at all.
        let model = Model::from_lines([
            spanned(9, "late", &[("outer", 7)]),
            spanned(3, "early", &[("outer", 7), ("inner", 1)]),
        ]);
        let state = State {
            columns: vec![
                Column::Time,
                Column::Message,
                Column::Span,
                Column::Field("id".to_owned()),
                Column::Field("missing".to_owned()),
            ],
            view: ViewMode::Spans,
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&model, &state).kind else {
            panic!("not a tree");
        };

        assert_eq!(tree.root.children[0].name, "outer");
        assert_eq!(
            tree.root.children[0].row,
            ["07:04:38.000003-000009", "", "7", ""]
        );
        // A span with the one event has the one time, not a range of it.
        assert_eq!(tree.root.children[0].children[0].row[0], "07:04:38.000003");
    }

    #[test]
    fn the_root_s_time_runs_from_the_first_event_to_the_last_in_any_span() {
        // The root holds every span, so its time is theirs as well as that of
        // the events outside every span, here the earliest and the latest.
        let model = Model::from_lines([
            spanned(9, "late", &[]),
            spanned(3, "early", &[("outer", 7)]),
            spanned(5, "middle", &[]),
        ]);
        let state = State {
            columns: vec![Column::Time, Column::Message],
            view: ViewMode::Spans,
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&model, &state).kind else {
            panic!("not a tree");
        };
        assert_eq!(tree.root.row, ["07:04:38.000003-000009", ""]);
    }

    #[test]
    fn a_span_s_last_time_leaves_off_the_parts_it_shares_with_its_first() {
        let at = |s: &str| s.parse::<Timestamp>().unwrap();
        let range = |a, b| time_range(at(a), at(b));

        assert_eq!(
            range("2026-08-24T09:00:00.0012Z", "2026-08-24T09:00:00.00135Z"),
            "09:00:00.001200-001350"
        );
        // Whole parts are left off, not every digit in common: `01` is not
        // cut down to `1` because the tens of the seconds did not change.
        assert_eq!(
            range("2026-08-24T09:00:00.5Z", "2026-08-24T09:00:01.5Z"),
            "09:00:00.500000-01.500000"
        );
        assert_eq!(
            range("2026-08-24T09:59:00Z", "2026-08-24T10:00:00Z"),
            "09:59:00.000000-10:00:00.000000"
        );
        // A day later at the same time of day would otherwise have nothing
        // left to show, and an hour into the next day would read as earlier.
        assert_eq!(
            range("2026-08-24T09:00:00Z", "2026-08-25T09:00:00Z"),
            "09:00:00.000000-09:00:00.000000"
        );
        assert_eq!(
            range("2026-08-24T23:30:00Z", "2026-08-25T00:30:00Z"),
            "23:30:00.000000-00:30:00.000000"
        );
    }

    #[test]
    fn the_span_column_heads_the_tree_and_is_left_out_of_the_table() {
        // Left out of the events' rows too: every event under a span would
        // have the same name in it.
        let model = Model::from_lines([spanned(1, "m", &[("outer", 1)])]);
        let state = State {
            columns: vec![Column::Span, Column::Message],
            sort: vec![(Column::Span, Order::Descending)],
            view: ViewMode::Spans,
            ..State::default()
        };
        let data = Cache::new().render(&model, &state);
        let DataKind::Tree(tree) = &data.kind else {
            panic!("not a tree");
        };

        assert_eq!(data.headers, ["message"]);
        assert_eq!(tree.heading, "span ▼");
        assert_eq!(tree.root.children[0].row, [""]);
        assert_eq!(tree.root.children[0].events.rows, [["m"]]);
    }

    #[test]
    fn the_events_view_keeps_the_span_column() {
        let model = Model::from_lines([spanned(1, "m", &[("outer", 1)])]);
        let data = rendered(&model, &[Column::Span, Column::Message], &[]);
        assert_eq!(data.headers, ["span", "message"]);
        assert_eq!(data.table().rows, [["outer", "m"]]);
    }

    #[test]
    fn sibling_spans_are_sorted_by_the_sort_columns() {
        // By a field descending, at the top and inside a span both, and
        // whether or not the column is on show.
        let model = Model::from_lines([
            spanned(1, "a", &[("p", 1)]),
            spanned(2, "b", &[("q", 3)]),
            spanned(3, "c", &[("r", 2)]),
            spanned(4, "d", &[("q", 3), ("x", 1)]),
            spanned(5, "e", &[("q", 3), ("y", 2)]),
        ]);
        let state = State {
            sort: vec![(Column::Field("id".to_owned()), Order::Descending)],
            ..State::default()
        };
        let tree = spans_view(&model, state);

        assert_eq!(
            outlines(&tree),
            [
                r#"q["b"][y["e"][], x["d"][]]"#,
                r#"r["c"][]"#,
                r#"p["a"][]"#
            ]
        );
    }

    #[test]
    fn a_sort_on_span_orders_spans_by_name() {
        // Started in the opposite order to their names, so that it is the
        // name and not the start which puts them in order.
        let model = Model::from_lines([
            spanned(1, "1", &[("c", 1)]),
            spanned(2, "2", &[("b", 1)]),
            spanned(3, "3", &[("a", 1)]),
        ]);
        let state = State {
            sort: vec![(Column::Span, Order::Ascending)],
            ..State::default()
        };
        let tree = spans_view(&model, state);
        assert_eq!(
            outlines(&tree),
            [r#"a["3"][]"#, r#"b["2"][]"#, r#"c["1"][]"#]
        );
    }

    #[test]
    fn a_sort_column_no_span_has_is_passed_over() {
        // No span has a level, so the level says nothing about their order
        // and the time after it decides -- rather than every span being
        // equal and the time never asked.
        let model = Model::from_lines([
            spanned(2, "late", &[("late", 1)]),
            spanned(1, "early", &[("early", 1)]),
        ]);
        let state = State {
            sort: vec![
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Descending),
            ],
            ..State::default()
        };
        let tree = spans_view(&model, state);
        assert_eq!(
            outlines(&tree),
            [r#"late["late"][]"#, r#"early["early"][]"#]
        );
    }

    #[test]
    fn spans_with_the_same_name_and_different_fields_are_two_nodes() {
        // Two calls of one instrumented function: tracing's JSON has no span
        // ids, so the fields are all that tells them apart.
        let model = Model::from_lines([
            spanned(1, "a", &[("call", 1)]),
            spanned(2, "b", &[("call", 2)]),
        ]);
        let tree = spans_view(&model, State::default());
        assert_eq!(outlines(&tree), [r#"call["a"][]"#, r#"call["b"][]"#]);
    }

    #[test]
    fn a_search_keeps_the_spans_the_term_is_in_or_under() {
        // `outer` is kept for the term in its child's field, though neither
        // holds an event with it: a span is searched as an event is, and an
        // event does not carry its span's fields. `other` has the term
        // nowhere in or under it.
        let model = Model::from_lines([
            traced(
                1,
                "drop",
                "",
                r#"{"name":"outer"},{"name":"inner","role":"keep"}"#,
            ),
            traced(2, "keep", "", r#"{"name":"kept"}"#),
            traced(3, "drop", "", r#"{"name":"other"}"#),
            MINIMAL.to_owned(),
        ]);
        let state = State {
            search: Some("keep".to_owned()),
            ..State::default()
        };
        let tree = spans_view(&model, state);

        assert_eq!(
            outlines(&tree),
            [r#"outer[][inner[][]]"#, r#"kept["keep"][]"#]
        );
        // The event outside every span was searched out too.
        assert!(tree.root.events.rows.is_empty());
    }

    #[test]
    fn a_highlight_marks_a_span_and_leaves_every_span_in_the_tree() {
        // A field of the span's own is marked in its column, as an event's
        // is; a span's time is the first of its range, so a mark there lines
        // up with the cell.
        let model = Model::from_lines([
            traced(1, "a", "", r#"{"name":"walk","route":"/walk"}"#),
            traced(2, "b", "", r#"{"name":"run"}"#),
        ]);
        let state = State {
            columns: vec![Column::Message, Column::Field("route".to_owned())],
            view: ViewMode::Spans,
            highlight: Some("walk".to_owned()),
            ..State::default()
        };
        let data = Cache::new().render(&model, &state);
        let DataKind::Tree(tree) = data.kind else {
            panic!("not a tree");
        };
        let [walk, run] = &tree.root.children[..] else {
            panic!("{tree:?}");
        };
        assert_eq!(walk.name_found, vec![0..4]);
        assert_eq!(walk.found, [(1, 1..5)]);
        assert!(run.name_found.is_empty() && run.found.is_empty());
    }

    /// An event with a message at a time, carrying `fields` besides, in
    /// `spans`, written as tracing writes a list of them.
    fn traced(micros: u32, message: &str, fields: &str, spans: &str) -> String {
        format!(
            r#"{{"timestamp":"2026-08-24T07:04:38.{micros:06}Z","level":"INFO","fields":{{"message":"{message}"{fields}}},"spans":[{spans}]}}"#
        )
    }

    /// A model of spans whose fields differ: two `request`s, one `GET` and
    /// one `PUT`, a `handler` in each and a `db` in the second, and a
    /// `startup` with a `worker` in it and neither carrying a field -- but
    /// an event in `startup` carrying `method` itself. One event is outside
    /// every span.
    fn fielded() -> Model {
        const GET: &str = r#"{"name":"request","method":"GET"}"#;
        const PUT: &str = r#"{"name":"request","method":"PUT"}"#;
        const HANDLER: &str = r#"{"name":"handler","route":"/"}"#;
        Model::from_lines([
            traced(1, "a", "", &format!("{GET},{HANDLER}")),
            traced(2, "b", "", GET),
            traced(
                3,
                "c",
                "",
                &format!(r#"{PUT},{HANDLER},{{"name":"db","sql":1}}"#),
            ),
            traced(4, "g", "", PUT),
            traced(5, "d", r#","method":"x""#, r#"{"name":"startup"}"#),
            traced(6, "f", "", r#"{"name":"startup"},{"name":"worker"}"#),
            traced(7, "e", "", ""),
        ])
    }

    /// The spans view of [`fielded`] under `filter`.
    fn filtered_spans(filter: &str) -> Arc<Tree> {
        let args = crate::cmd::args::parse_args(filter).unwrap();
        let state = State {
            filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
            ..State::default()
        };
        spans_view(&fielded(), state)
    }

    #[test]
    fn a_field_a_span_carries_keeps_the_span_and_everything_inside_it() {
        // What is inside a span reads its fields as its own, so every event
        // and span inside a `request` has a `method`. `startup` carries none,
        // but an event inside it does, so it is kept for the event to be
        // in; `worker` has nothing which does, and is left out.
        let tree = filtered_spans("field(method)");
        assert_eq!(
            outlines(&tree),
            [
                r#"request["b"][handler["a"][]]"#,
                r#"request["g"][handler[][db["c"][]]]"#,
                r#"startup["d"][]"#,
            ]
        );
        // Outside every span, an event has only its own fields.
        assert!(tree.root.events.rows.is_empty());
    }

    #[test]
    fn a_comparison_with_a_spans_field_reads_the_nearest_span_which_carries_it() {
        // The `PUT` request and everything in it; the event in `startup`
        // carries a `method` which is not `PUT`.
        assert_eq!(
            outlines(&filtered_spans("field(method) == PUT")),
            [r#"request["g"][handler[][db["c"][]]]"#]
        );
    }

    #[test]
    fn the_spans_around_a_span_a_field_is_found_in_are_kept_without_their_events() {
        // `db` carries `sql`, and the spans it is inside are kept for it to
        // be in -- but `g`, in one of them, has no `sql` to be kept for.
        assert_eq!(
            outlines(&filtered_spans("field(sql)")),
            [r#"request[][handler[][db["c"][]]]"#]
        );
        // And a filter which finds nothing leaves no span at all.
        assert!(filtered_spans("field(nonesuch)").is_empty());
    }

    #[test]
    fn a_filter_which_asks_about_no_field_keeps_every_span() {
        // The tree is still the shape of the trace when it is narrowed by
        // anything an event alone has.
        let tree = filtered_spans("message == d");
        assert_eq!(
            outlines(&tree),
            [
                r#"request[][handler[][]]"#,
                r#"request[][handler[][db[][]]]"#,
                r#"startup["d"][worker[][]]"#,
            ]
        );
    }

    #[test]
    fn the_events_view_reads_only_an_events_own_fields() {
        // Its table has no spans for an event to be drawn inside.
        let args = crate::cmd::args::parse_args("field(method)").unwrap();
        let state = State {
            columns: vec![Column::Message],
            filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
            ..State::default()
        };
        let data = Cache::new().render(&fielded(), &state);
        assert_eq!(column(&data), ["d"]);
    }

    #[test]
    fn a_spans_view_is_empty_only_with_no_spans_and_nothing_outside_them() {
        // Spans are kept whatever the filter leaves in them, so a filter
        // which leaves no event still leaves a tree to draw; only a model of
        // no spans, whose events outside them are all left out, has nothing.
        let args = crate::cmd::args::parse_args("message == nothing").unwrap();
        let empty = |lines: Vec<String>| {
            let state = State {
                columns: vec![Column::Message],
                view: ViewMode::Spans,
                filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
                ..State::default()
            };
            Cache::new()
                .render(&Model::from_lines(lines), &state)
                .is_empty_table()
        };
        assert!(!empty(vec![spanned(1, "a", &[("outer", 1)])]));
        assert!(empty(vec![MINIMAL.to_owned()]));
    }

    #[test]
    fn the_events_of_each_span_are_sorted_on_their_own() {
        // Sorted by message descending, which is not the order of their
        // times: each table follows the sort, while the spans, which have no
        // message, stay in the order they started.
        let model = Model::from_lines([
            spanned(1, "a", &[("first", 1)]),
            spanned(2, "c", &[("first", 1)]),
            spanned(3, "b", &[("first", 1)]),
            spanned(4, "z", &[("second", 1)]),
        ]);
        let state = State {
            sort: vec![(Column::Message, Order::Descending)],
            ..State::default()
        };
        let tree = spans_view(&model, state);

        assert_eq!(
            outlines(&tree),
            [r#"first["c", "b", "a"][]"#, r#"second["z"][]"#]
        );
    }

    #[test]
    fn the_rows_of_a_tree_are_every_span_and_every_table_in_it() {
        let model = Model::from_lines([
            spanned(1, "o", &[("outer", 1)]),
            spanned(2, "i", &[("outer", 1), ("inner", 1)]),
            spanned(3, "u", &[]),
        ]);
        let tree = spans_view(&model, State::default());
        let rows: Vec<&str> = tree.rows().map(|r| r[0].as_str()).collect();
        // Each span's own row, which has no message, before its table's.
        // `u` is outside every span, so it is in the root's table, ahead of
        // every span.
        assert_eq!(rows, ["", "u", "", "o", "", "i"]);
    }

    #[test]
    fn a_term_found_only_off_the_screen_marks_nothing() {
        // The row is shown because its target holds the term, but the target
        // is not a column on show, and a field of the same text as the
        // message is not the message's column.
        const EVENT: &str = r#"{"level":"INFO","fields":{"message":"plain"},"target":"demo::db"}"#;
        let model = Model::from_lines([EVENT]);

        let data = searched(&model, &[Column::Message], "db");
        assert_eq!(column(&data), ["plain"]);
        assert_eq!(data.table().found, [Vec::new()]);

        let data = searched(&model, &[Column::Message], "plain");
        assert_eq!(data.table().found, [vec![(0, 0..5)]]);
    }
}
