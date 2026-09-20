use std::{
    cmp::Ordering,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};

use jiff::Timestamp;

use crate::{
    cmd::Column,
    data::{
        filter::shown,
        json::Level,
        model::{Event, Model},
    },
    session::{Order, State},
};

#[derive(Debug, Clone, Default)]
pub enum Data {
    Table(Rc<Table>),
    //Tree,
    #[default]
    None,
}

#[derive(Debug, Clone)]
struct CachedData {
    data: Data,
    hash: u64,
}

impl CachedData {
    fn new(data: Data, model: &Model, state: &State) -> Self {
        CachedData {
            data,
            hash: hash(model, state),
        }
    }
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
        self.insert(CachedData::new(data.clone(), model, state));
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
}

/// Draw a model as the state says to: the columns it asks for, in the order it
/// sorts by, holding the events its filter and its search term leave.
///
/// Everything goes through [`Cache::render`], which is where an empty model is
/// turned away -- a model with no events at all is [`Data::None`] rather than a
/// table with no rows, since there is nothing yet to put headings over.
fn render(model: &Model, state: &State) -> Data {
    let (columns, sort) = columns_to_read(state);
    let mut rows: Vec<Vec<Option<ColumnValue>>> = model
        .events()
        .iter()
        .filter(|e| shown(model, e, state))
        .map(|e| columns.iter().map(|c| c.value(e, model)).collect())
        .collect();
    rows.sort_by(|a, b| compare_rows(a, b, &sort));

    Data::Table(Rc::new(Table {
        headers: headers(state),
        rows: rows
            .into_iter()
            .map(|row| stringify_row(row, &state.columns))
            .collect(),
    }))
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
                columns.push(*c);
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
        }
    }

    pub(super) fn stringify(&self, value: ColumnValue) -> String {
        match self {
            Column::Date => value.timestamp().strftime("%F").to_string(),
            Column::Time => value.timestamp().strftime("%T.%6f").to_string(),
            Column::Level => value.level().to_string(),
            Column::Message | Column::Span | Column::Target => value.string(),
        }
    }
}

#[derive(PartialEq, PartialOrd)]
pub(super) enum ColumnValue {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data::json;

    fn event(json: &str) -> json::Event {
        serde_json::from_str(json).unwrap()
    }

    fn model(lines: &[&str]) -> Model {
        lines.iter().map(|line| event(line)).collect()
    }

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
    fn rendered(model: &Model, columns: &[Column], sort: &[(Column, Order)]) -> Rc<Table> {
        let state = State {
            columns: columns.to_vec(),
            sort: sort.to_vec(),
            filter: None,
            sort_filters: Vec::new(),
            search: None,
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

    #[test]
    fn the_hash_of_a_model_and_a_state_follows_both_of_them() {
        let two = model(&[FIRST_READ, SECOND_READ]);
        let state = State::default();
        let before = hash(&two, &state);

        // The same pair again, built from scratch: the interning tables the
        // model's hash leaves out are rebuilt in the same order, so nothing
        // about a second reading of the same lines can differ.
        assert_eq!(
            before,
            hash(&model(&[FIRST_READ, SECOND_READ]), &State::default())
        );

        // A different model, same state.
        assert_ne!(before, hash(&model(&[FIRST_READ]), &state));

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
        let model = model(&[FIRST_READ, SECOND_READ]);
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
        let model = model(&[]);
        let mut cache = Cache::new();
        assert!(matches!(
            cache.render(&model, &State::default()),
            Data::None
        ));
        assert!(cache.entries.is_empty());
    }
}
