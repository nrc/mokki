use std::{
    cmp::Ordering,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    sync::Arc,
};

use jiff::Timestamp;

use crate::{
    cmd::Column,
    data::{
        filter::{Found, shown},
        json::Level,
        model::{Event, Model, Thread, Value},
    },
    session::{Order, State},
};

#[derive(Debug, Clone, Default)]
pub enum Data {
    /// Shared rather than copied: a rendering goes into the cache and onto the
    /// screen both. `Arc` and not `Rc` because the session it belongs to is
    /// read on the thread which rereads the input; see
    /// [`session::reload`](crate::session).
    Table(Arc<Table>),
    //Tree,
    #[default]
    None,
}

impl Data {
    /// Whether this is a table which came out with no rows in it.
    ///
    /// Not the same as [`Data::None`], which is a model with nothing in it at
    /// all: this is events which were read and then all left out, and the two
    /// are shown differently -- see
    /// [`ViewState::set_content`](crate::session::ViewState::set_content).
    pub fn is_empty_table(&self) -> bool {
        matches!(self, Data::Table(table) if table.rows.is_empty())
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
    /// An empty model is [`Data::None`] and is not cached: there is nothing to
    /// draw and nothing much to do again.
    pub fn render(&mut self, model: &Model, state: &State) -> Data {
        if model.events().is_empty() {
            return Data::None;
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
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
    /// Where the search term is in each row, as the index of a column and the
    /// characters of its cell the term covers. A row for each of `rows`, or
    /// none at all for a table which marks nothing.
    pub found: Vec<Vec<(usize, Range<usize>)>>,
}

/// Draw a model as the state says to: the columns it asks for, in the order it
/// sorts by, holding the events its filter and its search term leave.
///
/// Everything goes through [`Cache::render`], which is where an empty model is
/// turned away -- a model with no events at all is [`Data::None`] rather than a
/// table with no rows, since there is nothing yet to put headings over.
fn render(model: &Model, state: &State) -> Data {
    let (columns, sort) = columns_to_read(state);
    let mut rows: Vec<(Vec<Option<ColumnValue>>, Vec<Found>)> = model
        .events()
        .iter()
        .filter_map(|e| {
            let found = shown(model, e, state)?;
            Some((columns.iter().map(|c| c.value(e, model)).collect(), found))
        })
        .collect();
    rows.sort_by(|(a, _), (b, _)| compare_rows(a, b, &sort));

    let (rows, found) = rows
        .into_iter()
        .map(|(values, found)| {
            (
                stringify_row(values, &state.columns),
                found_cells(found, &state.columns),
            )
        })
        .unzip();

    Data::Table(Arc::new(Table {
        headers: headers(state),
        rows,
        found,
    }))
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

/// The heading over each displayed column.
///
/// A column which is sorted by carries an arrow saying which way, so that an
/// order set by a column off to the side of the table -- or one which is not
/// in it at all -- can still be read off the screen.
fn headers(state: &State) -> Vec<String> {
    state
        .columns
        .iter()
        .map(|c| match state.sort.iter().find(|(sc, _)| sc == c) {
            Some((_, order)) => format!("{c} {}", order.indicator()),
            None => c.to_string(),
        })
        .collect()
}

/// The columns to read a value for, and which of them to sort by.
///
/// Sorting reads a column's value, which does not need the column to be on
/// show: the displayed columns come first, followed by any sort column which
/// is not one of them, and the sort is given as indices into that list. The
/// extra values are dropped again by [`stringify_row`], once the rows are in
/// order.
fn columns_to_read(state: &State) -> (Vec<Column>, Vec<(usize, Order)>) {
    let mut columns = state.columns.clone();
    let sort = state
        .sort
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
        (Some(a), Some(b)) => {
            if a == b {
                None
            } else if a < b {
                Some(Ordering::Less)
            } else {
                Some(Ordering::Greater)
            }
        }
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

    pub(super) fn stringify(&self, value: ColumnValue) -> String {
        match self {
            Column::Date => value.timestamp().strftime("%F").to_string(),
            Column::Time => value.timestamp().strftime("%T.%6f").to_string(),
            Column::Level => value.level().to_string(),
            Column::Line | Column::ThreadId => value.number().to_string(),
            // A thread is drawn by its name, which is what a person reading
            // the log knows it as; the id is what is left when there is no
            // name.
            Column::Thread => match value.thread() {
                Thread {
                    name: Some(name), ..
                } => name,
                Thread { id: Some(id), .. } => id.to_string(),
                // `value` above keeps no thread which has neither.
                Thread { .. } => unreachable!(),
            },
            Column::Message
            | Column::Span
            | Column::Target
            | Column::Filename
            | Column::Location
            | Column::ThreadName => value.string(),
            // A field is whichever kind the log line made it, so the column
            // reads what it was given rather than one kind it knows.
            Column::Field(_) => value.loose_text(),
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

    /// Written back as a whole number, which is what every column holding one
    /// has: `Display` for `f64` prints `20f64` as `20`, not `20.0`.
    fn number(self) -> f64 {
        match self {
            ColumnValue::Number(n) => n,
            _ => unreachable!(),
        }
    }

    fn thread(self) -> Thread {
        match self {
            ColumnValue::Thread(t) => t,
            _ => unreachable!(),
        }
    }

    /// The text a value of no fixed kind is drawn as, which is what a field
    /// holds: the column cannot say in advance which kind it will be, so it
    /// reads whichever one the log line put there.
    pub(super) fn loose_text(self) -> String {
        match self {
            ColumnValue::Number(n) => n.to_string(),
            value => value.string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn rendered(model: &Model, columns: &[Column], sort: &[(Column, Order)]) -> Arc<Table> {
        let state = State {
            columns: columns.to_vec(),
            sort: sort.to_vec(),
            filter: None,
            sort_filters: Vec::new(),
            search: None,
            highlight: None,
        };
        match Cache::new().render(model, &state) {
            Data::Table(table) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    /// The one column a table holds, row by row.
    fn column(table: &Table) -> Vec<&str> {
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(&model, &[Column::Message], &[]);
        assert_eq!(column(&table), ["c", "a", "b"]);
    }

    #[test]
    fn a_column_sorted_by_twice_over_is_only_one_column_of_values() {
        // The sort columns are looked up in the displayed ones first, so a
        // column on show is not computed again to sort by -- and a column
        // sorted by does not widen the table.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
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
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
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
        let model = Model::from_lines([FIRST_READ]);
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
    fn sorting_by_date_does_not_render_it() {
        // `date` and `time` read the same value, so sorting by one of them
        // orders the table without putting the other's text in it.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let table = rendered(
            &model,
            &[Column::Message],
            &[(Column::Date, Order::Ascending)],
        );
        assert_eq!(column(&table), ["a", "b", "c"]);
    }

    /// Two events from different files, lines and threads, for the columns
    /// which read none of the fields the constants above carry.
    const IN_FILE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"INFO","fields":{"message":"a"},"filename":"src/main.rs","line_number":9,"threadName":"worker","threadId":"ThreadId(2)"}"#;
    const IN_OTHER_FILE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"INFO","fields":{"message":"b"},"filename":"src/lib.rs","line_number":100,"threadName":"main","threadId":"ThreadId(1)"}"#;

    #[test]
    fn the_source_and_thread_columns_are_drawn_from_the_event() {
        let model = Model::from_lines([IN_FILE]);
        let table = rendered(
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
            table.headers,
            ["filename", "line", "thread_name", "thread_id"]
        );
        // The whole path as the formatter emitted it, and the numbers without
        // a decimal point although they are carried as floats.
        assert_eq!(table.rows, [["src/main.rs", "9", "worker", "2"]]);
    }

    #[test]
    fn the_source_and_thread_columns_are_empty_when_the_event_has_none() {
        // The formatter gates each of these behind a builder flag, so an
        // event without them is the usual case rather than a broken one.
        let model = Model::from_lines([MINIMAL]);
        let table = rendered(
            &model,
            &[
                Column::Filename,
                Column::Line,
                Column::ThreadName,
                Column::ThreadId,
            ],
            &[],
        );

        assert_eq!(table.rows, [["", "", "", ""]]);
    }

    /// One event carrying a field of every kind there is to draw.
    const FIELDS: &str = r#"{"level":"INFO","fields":{"message":"a","count":3,"ratio":1.5,"route":"/api","ok":null,"tags":["x","y"],"peer":{"host":"h","port":80}}}"#;

    #[test]
    fn a_field_column_is_headed_and_drawn_as_it_was_asked_for() {
        let model = Model::from_lines([FIELDS, MINIMAL]);
        let table = rendered(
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
            table.headers,
            ["field(count)", "field(route)", "field(nonesuch)"]
        );
        // A field no event carries is an empty cell, the way any other
        // column with nothing in it is.
        assert_eq!(table.rows, [["3", "/api", ""], ["", "", ""]]);
    }

    #[test]
    fn a_field_is_drawn_as_whichever_kind_of_value_it_holds() {
        let model = Model::from_lines([FIELDS]);
        let table = rendered(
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
            table.rows,
            [["1.5", "null", "[x, y]", "{host: h, port: 80}", "a"]]
        );
    }

    #[test]
    fn a_numeric_field_orders_as_a_number() {
        // The reason a number is kept as one: as text, `10` sorts before `3`.
        const TEN: &str = r#"{"level":"INFO","fields":{"message":"b","count":10}}"#;
        let model = Model::from_lines([TEN, FIELDS]);
        let count = Column::Field("count".to_owned());
        let table = rendered(
            &model,
            std::slice::from_ref(&count),
            &[(count.clone(), Order::Ascending)],
        );
        assert_eq!(column(&table), ["3", "10"]);
    }

    #[test]
    fn a_location_is_the_file_and_the_line_the_way_a_compiler_writes_one() {
        const NO_LINE: &str =
            r#"{"level":"INFO","fields":{"message":"b"},"filename":"src/lib.rs"}"#;
        // A line number with no file to put it in is no location at all.
        const NO_FILE: &str = r#"{"level":"INFO","fields":{"message":"c"},"line_number":20}"#;
        let model = Model::from_lines([IN_FILE, NO_LINE, NO_FILE, MINIMAL]);
        let table = rendered(&model, &[Column::Location], &[]);

        assert_eq!(table.rows, [["src/main.rs:9"], ["src/lib.rs"], [""], [""]]);
    }

    #[test]
    fn a_thread_is_drawn_by_its_name_and_by_its_id_when_it_has_none() {
        // The name is what a person reading the log knows the thread as, so
        // it wins over the id when the formatter emitted both.
        const NAMELESS: &str =
            r#"{"level":"INFO","fields":{"message":"a"},"threadId":"ThreadId(7)"}"#;
        let model = Model::from_lines([IN_FILE, NAMELESS, MINIMAL]);
        let table = rendered(&model, &[Column::Thread], &[]);

        // The event with no thread at all leaves the cell empty.
        assert_eq!(table.rows, [["worker"], ["7"], [""]]);
    }

    #[test]
    fn a_thread_the_formatter_named_in_no_way_we_read_is_no_thread() {
        // The id is there but is not spelled `ThreadId(n)`, and there is no
        // name, so neither half of the thread is known: `thread` is empty,
        // which is what makes it true exactly when one of the two halves is.
        const ODD_ID: &str = r#"{"level":"INFO","fields":{"message":"a"},"threadId":"worker-3"}"#;
        let model = Model::from_lines([ODD_ID]);
        let table = rendered(
            &model,
            &[Column::Thread, Column::ThreadName, Column::ThreadId],
            &[],
        );

        assert_eq!(table.rows, [["", "", ""]]);
    }

    #[test]
    fn threads_sort_by_id_and_then_by_name() {
        // Two ids order as numbers, and a thread with no id sorts before
        // every thread which has one rather than by its name against theirs.
        const NAMED_ONLY: &str = r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"c"},"threadName":"aaa"}"#;
        let model = Model::from_lines([IN_FILE, IN_OTHER_FILE, NAMED_ONLY]);
        let table = rendered(
            &model,
            &[Column::Thread],
            &[(Column::Thread, Order::Ascending)],
        );
        assert_eq!(column(&table), ["aaa", "main", "worker"]);
    }

    #[test]
    fn a_line_orders_as_a_number_not_as_its_text() {
        // The case the number is for: as text, `100` sorts before `9`.
        let model = Model::from_lines([IN_OTHER_FILE, IN_FILE]);
        let table = rendered(&model, &[Column::Line], &[(Column::Line, Order::Ascending)]);
        assert_eq!(column(&table), ["9", "100"]);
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
                data: Data::None,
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
        match (rendered, found) {
            (Data::Table(a), Data::Table(b)) => {
                assert_eq!(a.headers, b.headers);
                assert_eq!(a.rows, b.rows);
            }
            other => panic!("not two tables: {other:?}"),
        }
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
            data: Data::None,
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
            cache.render(&model, &State::default()),
            Data::None
        ));
        assert!(cache.entries.is_empty());
    }

    /// The table a search renders to, showing `columns` in message order.
    fn searched(model: &Model, columns: &[Column], term: &str) -> Arc<Table> {
        let state = State {
            columns: columns.to_vec(),
            sort: vec![(Column::Message, Order::Ascending)],
            filter: None,
            sort_filters: Vec::new(),
            highlight: None,
            search: Some(term.to_owned()),
        };
        match Cache::new().render(model, &state) {
            Data::Table(table) => table,
            other => panic!("not a table: {other:?}"),
        }
    }

    #[test]
    fn where_the_term_was_found_moves_with_its_row() {
        // Read in one order and drawn in another, so a mark left where its
        // event was read would land on the wrong row.
        const LATER: &str = r#"{"level":"INFO","fields":{"message":"z ab ab"}}"#;
        const EARLIER: &str = r#"{"level":"INFO","fields":{"message":"ab"}}"#;
        let model = Model::from_lines([LATER, EARLIER]);
        let table = searched(&model, &[Column::Level, Column::Message], "ab");

        assert_eq!(table.rows[0][1], "ab");
        assert_eq!(table.found, [vec![(1, 0..2)], vec![(1, 2..4), (1, 5..7)]]);
    }

    #[test]
    fn where_the_term_was_found_is_counted_in_characters() {
        // A cell is drawn a character to a column, so a byte offset would put
        // the mark after an accent somewhere to the right of the term.
        const ACCENTED: &str = r#"{"level":"INFO","fields":{"message":"déjà vu"}}"#;
        let model = Model::from_lines([ACCENTED]);
        let table = searched(&model, &[Column::Message], "vu");

        assert_eq!(table.found, [vec![(0, 5..7)]]);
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
            match Cache::new().render(&model, &state) {
                Data::Table(table) => table,
                other => panic!("not a table: {other:?}"),
            }
        };

        let table = highlighted(None);
        assert_eq!(column(&table), ["ab", "ab cde"]);
        assert_eq!(table.found, [vec![], vec![(0, 3..6)]]);

        let table = highlighted(Some("ab"));
        assert_eq!(column(&table), ["ab", "ab cde"]);
        assert_eq!(table.found, [vec![(0, 0..2)], vec![(0, 0..2), (0, 3..6)]]);

        // The search still narrows the table, and the highlight does not
        // widen it again.
        let table = highlighted(Some("cde"));
        assert_eq!(column(&table), ["ab cde"]);
    }

    #[test]
    fn a_term_found_only_off_the_screen_marks_nothing() {
        // The row is shown because its target holds the term, but the target
        // is not a column on show, and a field of the same text as the
        // message is not the message's column.
        const EVENT: &str = r#"{"level":"INFO","fields":{"message":"plain"},"target":"demo::db"}"#;
        let model = Model::from_lines([EVENT]);

        let table = searched(&model, &[Column::Message], "db");
        assert_eq!(column(&table), ["plain"]);
        assert_eq!(table.found, [Vec::new()]);

        let table = searched(&model, &[Column::Message], "plain");
        assert_eq!(table.found, [vec![(0, 0..5)]]);
    }
}
