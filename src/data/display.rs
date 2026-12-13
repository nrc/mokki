use std::{
    borrow::Cow,
    cmp::Ordering,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    slice,
    sync::Arc,
};

use jiff::Timestamp;

use crate::{
    cmd::{
        Column,
        predicate::{Atom, Predicate},
    },
    data::{
        equivalence::Equivalences,
        filter::{Filter, Found, filtered, shown, span_found, span_matches},
        json::Level,
        model::{Event, EventId, Model, SPAN_SEPARATOR, Span, SpanId, Thread, Value, id_prefix},
        number::Number,
    },
    session::{CurrentSelection, Order, State, ViewMode, tree::is_inside},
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
            DataKind::Grouped(groups) => groups.is_empty(),
            DataKind::None => false,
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
    /// Each element in the outer Vec is `(group description, group data)`. Where the group description
    /// has an entry for each column the data is being grouped by.
    Grouped(Vec<(Vec<String>, Arc<Table>)>),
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
    /// The window's span or, without a window, the whole trace as a span: its
    /// children are the spans at the top of the tree, and its events those in
    /// none of them, which have nowhere else to be drawn.
    pub root: SpanNode,
    /// The widest cell in each column of every row in the tree, as
    /// [`Table::widths`] has them for a table: all of them, and not only those
    /// on the screen, so that the columns hold still as the tree is walked.
    pub widths: Vec<usize>,
    /// Whether each span's table is a histogram rather than its events.
    pub histogram: bool,
}

impl Tree {
    /// Whether there is nothing to draw: no spans, and no event outside them
    /// on show. A filter or a search leaves out the spans it finds nothing
    /// in; see [`span_nodes`].
    pub fn is_empty(&self) -> bool {
        self.root.children.is_empty() && self.root.events.rows.is_empty()
    }
}

/// The name drawn for the whole trace as a span; see [`Tree::root`].
pub const ROOT_NAME: &str = "<root>";

/// The path of the whole trace as a span, which is no span's.
pub const ROOT_PATH: &str = "";

/// One span in the [`Tree`], and the spans opened inside it.
#[derive(Debug, Clone)]
pub struct SpanNode {
    /// Which span this is, for the view to keep what it has opened and
    /// selected by as the tree is rendered again under it. `None` for the
    /// whole trace, which is no span of the model's.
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
    /// How many rows [`SpanNode::rows`] has, worked out once rather than by
    /// walking the tree for each count the view asks for.
    pub count: usize,
    /// The spans `squash` folded into this node, `id` first: only `id` for
    /// a node which is one span, and none for the whole trace.
    spans: Vec<SpanId>,
}

impl SpanNode {
    /// The spans `squash` folded into this node, `id` first.
    pub fn spans(&self) -> &[SpanId] {
        &self.spans
    }

    /// What [`SpanNode::count`] is, from the rest.
    fn counted(mut self) -> SpanNode {
        self.count =
            1 + self.events.rows.len() + self.children.iter().map(|c| c.count).sum::<usize>();
        self
    }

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
    /// Of the state it was made from.
    hash: u64,
}

/// How many renderings are kept. Few, since each can take more memory than the
/// log it was made from, so the cache is a list and no more.
const CACHE_SIZE: usize = 8;

/// The renderings we can hand back instead of doing again.
///
/// Held most recently read first, and among the entries never read again, most
/// recently inserted first -- so the entry to drop when the cache is full is
/// always the last one.
#[derive(Debug, Default)]
pub struct Cache {
    /// The hash of the model every entry was made from. Input only moves on,
    /// so once the model has changed nothing asks for those again, and each
    /// can be as big as the log.
    model: u64,
    entries: Vec<CachedData>,
}

impl Cache {
    pub const fn new() -> Cache {
        Cache {
            model: 0,
            entries: Vec::new(),
        }
    }

    /// The rendering made from the state with this hash, if it is still here. Reading one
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

        if self.model != model.get_hash() {
            self.model = model.get_hash();
            self.entries.clear();
        }
        let hash = hash(state);
        if let Some(data) = self.get(hash) {
            return data;
        }

        let data = Renderer::new(model, state).render();
        self.insert(CachedData {
            data: data.clone(),
            hash,
        });
        data
    }
}

fn hash(state: &State) -> u64 {
    let mut hasher = DefaultHasher::new();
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
    /// The widest cell in each column, in characters, so that the view can
    /// size its columns without measuring every cell on every frame.
    pub widths: Vec<usize>,
    /// The event each row is, for a side bar which follows the selection.
    /// None at all for a histogram, whose rows are no events.
    pub ids: Vec<EventId>,
    /// How many events each row stands for, more than one where `squash`
    /// has folded some together. None at all for a table whose rows are one
    /// event each, or no events.
    pub counts: Vec<usize>,
    /// Each event folded into a row after its first, beside that first event,
    /// which is the one in `ids`.
    folded: Vec<(EventId, EventId)>,
}

impl Table {
    pub fn new(rows: Vec<Vec<String>>, found: Vec<Vec<(usize, Range<usize>)>>) -> Table {
        Table {
            widths: widest(&rows),
            rows,
            found,
            ids: Vec::new(),
            counts: Vec::new(),
            folded: Vec::new(),
        }
    }

    /// The row `event` is drawn on, on its own or folded into it, if it is on
    /// show.
    pub fn row_of(&self, event: EventId) -> Option<usize> {
        let folded = self.folded.iter().find(|(e, _)| *e == event);
        let first = folded.map_or(event, |(_, first)| *first);
        self.ids.iter().position(|id| *id == first)
    }

    /// How many events the rows stand for.
    pub fn events(&self) -> usize {
        match self.counts.is_empty() {
            true => self.rows.len(),
            false => self.counts.iter().sum(),
        }
    }
}

/// The widest cell in each column of `rows`, in characters.
pub fn widest<'a>(rows: impl IntoIterator<Item = &'a Vec<String>>) -> Vec<usize> {
    let mut widths: Vec<usize> = Vec::new();
    for row in rows {
        if widths.len() < row.len() {
            widths.resize(row.len(), 0);
        }
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    widths
}

/// What every table in one rendering is drawn from, worked out once.
///
/// Made by [`Cache::render`], which is where an empty model is turned away -- a
/// model with no events at all is [`DataKind::None`] rather than a table with
/// no rows, since there is nothing yet to put headings over.
struct Renderer<'a> {
    model: &'a Model,
    state: &'a State,
    filter: Option<Filter<'a>>,
    /// The columns on show; see [`shown_columns`].
    columns: Vec<Column>,
    /// The columns to read a value for, and which of those to sort by; see
    /// [`columns_to_read`].
    to_read: Vec<Column>,
    sort: Vec<(usize, Order)>,
    /// How each column is counted, for a histogram; `None` where the tables
    /// are of the events themselves.
    bins: Option<Vec<Bins>>,
}

impl<'a> Renderer<'a> {
    fn new(model: &'a Model, state: &'a State) -> Renderer<'a> {
        let columns = shown_columns(state);
        let (to_read, sort) = columns_to_read(&columns, &state.sort);
        let mut renderer = Renderer {
            model,
            state,
            filter: state
                .filter
                .as_ref()
                .map(|p| Filter::new(p, model, &state.equivalences)),
            columns,
            to_read,
            sort,
            bins: None,
        };
        if state.histogram {
            renderer.bins = Some(renderer.bins(&renderer.shown_events(model.events())));
        }
        renderer
    }

    /// The columns the state asks for, in the order it sorts by, holding the
    /// events its filter and its search term leave -- as one table, or as a
    /// table for each span or group.
    fn render(&self) -> Data {
        let events = self.model.events();
        Data {
            headers: self
                .columns
                .iter()
                .map(|c| heading(c, self.state))
                .collect(),
            kind: match &self.state.view {
                ViewMode::Events => DataKind::Table(Arc::new(self.table(events, events))),
                ViewMode::Spans => DataKind::Tree(Arc::new(self.span_tree())),
                ViewMode::Grouped(group_by) => DataKind::Grouped(self.groups(group_by)),
            },
        }
    }

    /// Whether events are drawn inside their spans; see [`shown`].
    fn nested(&self) -> bool {
        self.state.view == ViewMode::Spans
    }

    fn value(&self, column: &Column, event: &'a Event) -> Option<ColumnValue<'a>> {
        column.value(event, self.model, &self.state.equivalences)
    }

    /// A span's value for each of [`Renderer::to_read`], to sort siblings by.
    fn span_values(&self, id: SpanId) -> Vec<Option<ColumnValue<'a>>> {
        let span = self.model.span(id);
        self.to_read
            .iter()
            .map(|c| c.span_value(span, &self.state.equivalences))
            .collect()
    }

    /// [`filtered`] for an event of this rendering.
    fn filtered(&self, event: &Event) -> Option<(bool, Vec<Found>)> {
        filtered(
            self.model,
            event,
            self.nested(),
            self.state,
            self.filter.as_ref(),
        )
    }

    /// Those of `events` the state leaves; see [`shown`].
    fn shown_events(&self, events: impl IntoIterator<Item = &'a Event>) -> Vec<&'a Event> {
        let filter = self.filter.as_ref();
        events
            .into_iter()
            .filter(|e| shown(self.model, e, self.nested(), self.state, filter).is_some())
            .collect()
    }

    /// A histogram of those of `under` which are on show, or else a table of
    /// those of `own`. They are the same but for a span, whose histogram counts
    /// every event inside it, however deep.
    fn table(
        &self,
        under: impl IntoIterator<Item = &'a Event>,
        own: impl IntoIterator<Item = &'a Event>,
    ) -> Table {
        match &self.bins {
            Some(bins) => self.histogram(bins, &self.shown_events(under)),
            None => self.sorted_table(own.into_iter().filter_map(|e| {
                let (searched, found) = self.filtered(e)?;
                Some((e, searched, found))
            })),
        }
    }

    /// The events the state leaves, in groups which share a value for each of
    /// `group_by`, or a range of values; see [`Ranges`]. A group is described by
    /// a `column = value` for each column, and its events sorted as the state
    /// says.
    ///
    /// The groups are in the order of their values, ascending unless a grouping
    /// column is sorted by descending. An event with no value for a column is in
    /// a group of its own, first, as a missing value sorts.
    ///
    /// The groups and their ranges are those of the events the search keeps: the
    /// events around them, which a search with context shows too, come only from
    /// inside a group, and never make one of their own. A histogram counts only
    /// what the search keeps.
    fn groups(&self, group_by: &[Column]) -> Vec<(Vec<String>, Arc<Table>)> {
        let mut events: Vec<(GroupKey, &Event, bool, Vec<Found>)> = self
            .model
            .events()
            .iter()
            .filter_map(|e| {
                let (searched, found) = self.filtered(e)?;
                let keys = group_by.iter().map(|c| self.value(c, e)).collect();
                Some((keys, e, searched, found))
            })
            .collect();

        let mut ranges = Vec::new();
        for (i, column) in group_by.iter().enumerate() {
            let searched = events.iter().filter(|(_, _, searched, _)| *searched);
            let column_ranges = Ranges::new(column, searched.map(|(keys, ..)| &keys[i]));
            if let Some(r) = &column_ranges {
                // A value in no range is one only the search left out, so
                // there is no group for its event to be in.
                events.retain_mut(|(keys, ..)| match keys[i].take() {
                    Some(value) => {
                        keys[i] = r.bucket(value);
                        keys[i].is_some()
                    }
                    None => true,
                });
            }
            ranges.push(column_ranges);
        }

        let order: Vec<(usize, Order)> = group_by
            .iter()
            .enumerate()
            .map(|(i, c)| (i, sort_order(self.state, c)))
            .collect();
        events.sort_by(|(a, ..), (b, ..)| compare_rows(a, b, &order));

        let mut groups: Vec<(GroupKey, Vec<_>)> = Vec::new();
        for (keys, event, searched, found) in events {
            match groups.last_mut() {
                Some((last, members)) if compare_rows(last, &keys, &order).is_eq() => {
                    members.push((event, searched, found))
                }
                _ => groups.push((keys, vec![(event, searched, found)])),
            }
        }

        groups
            .into_iter()
            .filter(|(_, members)| members.iter().any(|(_, searched, _)| *searched))
            .map(|(keys, members)| {
                let description = group_by
                    .iter()
                    .zip(keys)
                    .zip(&ranges)
                    .map(|((column, key), ranges)| {
                        format!("{column} = {}", value_text(column, key, ranges.as_ref()))
                    })
                    .collect();
                let table = match &self.bins {
                    Some(bins) => {
                        let members: Vec<&Event> = members
                            .iter()
                            .filter(|(_, searched, _)| *searched)
                            .map(|(e, ..)| *e)
                            .collect();
                        self.histogram(bins, &members)
                    }
                    None => self.sorted_table(members),
                };
                (description, Arc::new(table))
            })
            .collect()
    }

    /// The [`Bins`] for each column, from every event on show.
    fn bins(&self, events: &[&'a Event]) -> Vec<Bins> {
        self.columns
            .iter()
            .map(|column| {
                let values: Vec<_> = events.iter().map(|e| self.value(column, e)).collect();
                let mut bins = Bins {
                    column: column.clone(),
                    ranges: Ranges::new(column, values.iter()),
                    order: sort_order(self.state, column),
                    widths: (0, 0),
                };
                for (value, count) in self.count(&bins, events) {
                    bins.widths.0 = bins.widths.0.max(value.chars().count() + 1);
                    bins.widths.1 = bins.widths.1.max(count.to_string().len());
                }
                bins
            })
            .collect()
    }

    /// Each value among `events` of a column, or each range, with how many of
    /// them hold it, in the order `group` puts groups in.
    ///
    /// Nothing for `time`, which is only shown for a span's time range.
    fn count(&self, bins: &Bins, events: &[&'a Event]) -> Vec<(String, usize)> {
        if bins.column == Column::Time {
            return Vec::new();
        }
        let mut values: Vec<Option<ColumnValue>> = events
            .iter()
            .map(|e| {
                let value = self.value(&bins.column, e);
                match &bins.ranges {
                    Some(r) => value.and_then(|v| r.bucket(v)),
                    None => value,
                }
            })
            .collect();
        let order = [(0, bins.order)];
        values.sort_by(|a, b| compare_rows(slice::from_ref(a), slice::from_ref(b), &order));
        values
            .chunk_by(|a, b| compare_values(a, b).is_none())
            .map(|chunk| {
                let value = chunk[0].as_ref().map(ColumnValue::reborrow);
                let text = value_text(&bins.column, value, bins.ranges.as_ref());
                (text, chunk.len())
            })
            .collect()
    }

    /// `events` counted by each column's values: a column of `value: count`
    /// cells, the value to the left and the count to the right. Columns hold
    /// different numbers of values, so the shorter ones are blank at the foot.
    fn histogram(&self, bins: &[Bins], events: &[&'a Event]) -> Table {
        let columns: Vec<Vec<String>> = bins
            .iter()
            .map(|b| {
                let (value_width, count_width) = b.widths;
                self.count(b, events)
                    .into_iter()
                    .map(|(value, count)| {
                        format!(
                            "{:<value_width$} {count:>count_width$}",
                            format!("{value}:")
                        )
                    })
                    .collect()
            })
            .collect();
        let height = columns.iter().map(Vec::len).max().unwrap_or(0);
        let rows = (0..height)
            .map(|i| {
                columns
                    .iter()
                    .map(|c| c.get(i).cloned().unwrap_or_default())
                    .collect()
            })
            .collect();
        Table::new(rows, Vec::new())
    }

    /// Every span in the window, each with a table of its own events which are
    /// on show.
    ///
    /// Every table is sorted as the state says, on its own, and so is every list
    /// of sibling spans; see [`Renderer::span_nodes`].
    fn span_tree(&self) -> Tree {
        let model = self.model;
        let window = self.state.filter.as_ref().and_then(Predicate::span_window);
        let root = match &window {
            Some(path) => match span_at(model, model.root_spans(), path) {
                Some(id) => self.span_node(id, &self.span_values(id)),
                None => self.whole_trace(&[]),
            },
            None => self.whole_trace(model.root_spans()),
        };
        Tree {
            heading: heading(&Column::Span, self.state),
            window,
            widths: widest(root.rows()),
            root,
            histogram: self.state.histogram,
        }
    }

    /// The whole trace as a span, with `spans` inside it. It has no fields, and
    /// its time is every event's.
    fn whole_trace(&self, spans: &[SpanId]) -> SpanNode {
        let events = self.model.events();
        let times = || events.iter().filter_map(|e| e.time);
        SpanNode {
            id: None,
            name: ROOT_NAME.to_owned(),
            path: ROOT_PATH.to_owned(),
            row: span_row(
                times().min(),
                times().max(),
                vec![String::new(); self.columns.len()],
                &self.columns,
            ),
            found: Vec::new(),
            name_found: Vec::new(),
            events: self.table(events, events.iter().filter(|e| e.span.is_none())),
            children: self.span_nodes(spans),
            count: 0,
            spans: Vec::new(),
        }
        .counted()
    }

    /// The node for one span, whether or not there is anything on show in it.
    /// `values` are its own for [`Renderer::to_read`].
    fn span_node(&self, id: SpanId, values: &[Option<ColumnValue>]) -> SpanNode {
        let span = self.model.span(id);
        let (_, found) = span_found(span, self.state);
        let name_found = found
            .iter()
            .filter(|f| f.column == Column::Span)
            .map(|f| f.position..f.position + f.length)
            .collect();
        SpanNode {
            id: Some(id),
            name: span.name.clone(),
            path: span.path.clone(),
            row: span_row(
                span.first_time(),
                span.last_time(),
                stringify_row(values, &self.columns),
                &self.columns,
            ),
            found: found_cells(found, &self.columns),
            name_found,
            events: self.table(events_under(self.model, span), own_events(self.model, span)),
            children: self.span_nodes(span.children()),
            count: 0,
            spans: vec![id],
        }
        .counted()
    }

    /// The nodes for a list of sibling spans. Under a filter, a span is kept
    /// where it holds something on show -- an event, or a span which is kept --
    /// so that the spans around an event the filter keeps are drawn for the
    /// event to be inside.
    ///
    /// A filter which asks about a field, which spans carry as events do, also
    /// keeps a span which passes it itself, so that the spans a field is found
    /// in are drawn with what is inside them. What is inside a span reads the
    /// span's fields as its own; see [`Subject`](crate::data::filter).
    ///
    /// A search leaves out a span in the same way: one is kept where the term is
    /// in it, or in something inside it.
    ///
    /// The siblings are sorted as events are, by what each span has of its own
    /// for the sort columns, `span` being its name. A column no span has a value
    /// for -- the level, the message -- tells no two apart and is passed over,
    /// so siblings it would have sorted keep the order they started in.
    fn span_nodes(&self, spans: &[SpanId]) -> Vec<SpanNode> {
        let mut spans: Vec<(SpanId, Vec<Option<ColumnValue>>)> =
            spans.iter().map(|&id| (id, self.span_values(id))).collect();
        spans.sort_by(|(_, a), (_, b)| compare_rows(a, b, &self.sort));

        let nodes = spans
            .into_iter()
            .map(|(id, values)| self.span_node(id, &values))
            .filter(|node| {
                let span = self.model.span(node.spans[0]);
                !node.events.rows.is_empty()
                    || !node.children.is_empty()
                    || span_found(span, self.state).0 && self.keeps_span(span)
            })
            .collect();
        match self.state.squash.spans {
            true => self.squash_nodes(nodes),
            false => nodes,
        }
    }

    /// Whether the filter, and the columns a `sort` line required, which are as
    /// much a filter, keep a span with nothing on show inside it.
    fn keeps_span(&self, span: &Span) -> bool {
        let State {
            filter,
            sort_filters: required,
            equivalences,
            ..
        } = self.state;
        if filter.is_none() && required.is_empty() {
            return true;
        }
        let asks = filter.as_ref().is_some_and(asks_about_a_field)
            || required.iter().any(|c| matches!(c, Column::Field(_)));
        let matches = |filter: &Filter| span_matches(self.model, span, filter);
        asks && self.filter.as_ref().is_none_or(matches)
            && required
                .iter()
                .all(|c| matches(&Filter::Has(c, equivalences)))
    }

    /// Sibling nodes with those next to each other whose names start alike
    /// squashed into one; see [`id_prefix`].
    fn squash_nodes(&self, nodes: Vec<SpanNode>) -> Vec<SpanNode> {
        let name = |node: &SpanNode| id_prefix(&self.model.span(node.spans[0]).name);
        let mut runs: Vec<Vec<SpanNode>> = Vec::new();
        for node in nodes {
            match runs.last_mut() {
                Some(run) if name(&run[0]) == name(&node) => run.push(node),
                _ => runs.push(vec![node]),
            }
        }
        let unsquashed = |run: &[SpanNode]| {
            run.iter().flat_map(|n| &n.spans).any(|&id| {
                self.state
                    .squash
                    .unsquashed
                    .contains(&CurrentSelection::Span(id))
            })
        };
        runs.into_iter()
            .flat_map(|run| match run.len() {
                1 => run,
                _ if unsquashed(&run) => run,
                _ => vec![self.squashed_node(run)],
            })
            .collect()
    }

    /// One node for spans squashed together, holding the events of all of them
    /// and the spans inside all of them -- which are sorted and squashed again,
    /// since those of one span can now sit next to those of another.
    ///
    /// The node is the first span's to the view, which keeps what it has opened
    /// and selected by its id.
    fn squashed_node(&self, mut nodes: Vec<SpanNode>) -> SpanNode {
        let mut children: Vec<SpanNode> = nodes
            .iter_mut()
            .flat_map(|n| std::mem::take(&mut n.children))
            .collect();
        let sort_values = |node: &SpanNode| self.span_values(node.spans[0]);
        children.sort_by(|a, b| compare_rows(&sort_values(a), &sort_values(b), &self.sort));
        let children = self.squash_nodes(children);

        let first = nodes.remove(0);
        let ids: Vec<SpanId> = first
            .spans
            .iter()
            .chain(nodes.iter().flat_map(|n| &n.spans))
            .copied()
            .collect();
        let spans: Vec<&'a Span> = ids.iter().map(|&id| self.model.span(id)).collect();

        let (cells, found) = squashed_cells(
            &self.columns,
            |_, c| {
                let values: Vec<_> = spans
                    .iter()
                    .map(|s| c.span_value(s, &self.state.equivalences))
                    .collect();
                squashed_cell(c, &values.iter().collect::<Vec<_>>())
            },
            first.found,
        );
        let row = span_row(
            spans.iter().filter_map(|s| s.first_time()).min(),
            spans.iter().filter_map(|s| s.last_time()).max(),
            cells,
            &self.columns,
        );

        let names: Vec<String> = spans.iter().map(|s| s.name.clone()).collect();
        let (name, same_name) = squashed_text(&names);
        let count = count_prefix(ids.len());
        let shift = count.chars().count();
        let name_found = match same_name {
            true => first
                .name_found
                .into_iter()
                .map(|r| r.start + shift..r.end + shift)
                .collect(),
            false => Vec::new(),
        };

        let events = self.table(
            spans.iter().flat_map(|s| events_under(self.model, s)),
            spans.iter().flat_map(|s| own_events(self.model, s)),
        );

        SpanNode {
            id: first.id,
            name: format!("{count}{name}"),
            path: first.path,
            row,
            found,
            name_found,
            events,
            children,
            count: 0,
            spans: ids,
        }
        .counted()
    }

    /// A table of `events`, each with whether the search keeps it and where the
    /// search and highlighted terms are in it, in the order the state sorts by.
    /// Rows no sort column separates keep the order `events` is in.
    ///
    /// An event the search does not keep is shown only within the search's
    /// context of one it does, which is counted in rows of this table -- so only
    /// once it has been sorted.
    fn sorted_table(
        &self,
        events: impl IntoIterator<Item = (&'a Event, bool, Vec<Found>)>,
    ) -> Table {
        let mut rows: Vec<_> = events
            .into_iter()
            .map(|(e, searched, found)| {
                let values: Vec<_> = self.to_read.iter().map(|c| self.value(c, e)).collect();
                (values, searched, found, self.model.event_id(e))
            })
            .collect();
        rows.sort_by(|(a, ..), (b, ..)| compare_rows(a, b, &self.sort));

        let searched: Vec<bool> = rows.iter().map(|(_, searched, ..)| *searched).collect();
        let rows: Vec<_> = rows
            .into_iter()
            .zip(in_context(&searched, self.state.search_context))
            .filter(|(_, kept)| *kept)
            .map(|((values, _, found, id), _)| (values, found, id))
            .collect();

        // The spans view draws the count in the tree column, which is empty
        // beside an event.
        let prefix = !self.nested();
        let squash = &self.state.squash;
        let mut ids = Vec::new();
        let mut counts = Vec::new();
        let mut folded = Vec::new();
        let (rows, found) = rows
            .chunk_by(|(.., a), (.., b)| {
                squash.events
                    && squash_key(self.model.event(*a)) == squash_key(self.model.event(*b))
            })
            .flat_map(|run| {
                let first = CurrentSelection::Event(run[0].2);
                match squash.unsquashed.contains(&first) {
                    true => run.chunks(1),
                    false => run.chunks(run.len()),
                }
            })
            .map(|run| {
                let (values, found, id) = &run[0];
                ids.push(*id);
                counts.push(run.len());
                folded.extend(run[1..].iter().map(|(.., e)| (*e, *id)));
                let found = found_cells(found.clone(), &self.columns);
                if run.len() == 1 {
                    return (stringify_row(values, &self.columns), found);
                }
                squashed_row(
                    &self.columns,
                    run.iter().map(|(values, ..)| values),
                    found,
                    prefix,
                )
            })
            .unzip();

        Table {
            ids,
            counts,
            folded,
            ..Table::new(rows, found)
        }
    }
}

/// The columns drawn in the main panel's table, or under its tree. The spans
/// view leaves out the `span` column wherever it is in the list: the tree
/// down the left is that column, and every event under a span would have
/// the one name in it. The grouped view leaves out the columns it groups by
/// for the same reason. A histogram leaves out the times, which are almost
/// all different -- except in the spans view, for the span's own rows; see
/// [`Bins::count`].
fn shown_columns(state: &State) -> Vec<Column> {
    state
        .columns
        .iter()
        .filter(|c| match &state.view {
            ViewMode::Events => true,
            ViewMode::Spans => **c != Column::Span,
            ViewMode::Grouped(group_by) => !group_by.contains(c),
        })
        .filter(|c| {
            !state.histogram
                || match c {
                    Column::Date => false,
                    Column::Time => state.view == ViewMode::Spans,
                    _ => true,
                }
        })
        .cloned()
        .collect()
}

/// The direction a column is sorted in, ascending where it is not sorted by.
fn sort_order(state: &State, column: &Column) -> Order {
    state
        .sort
        .iter()
        .find(|(c, _)| c == column)
        .map(|(_, o)| *o)
        .unwrap_or_default()
}

/// A value, or the index of its range where the column is grouped by range,
/// as the text a group or a histogram describes it with.
fn value_text(column: &Column, value: Option<ColumnValue>, ranges: Option<&Ranges>) -> String {
    match (value, ranges) {
        (None, _) => String::new(),
        (Some(ColumnValue::Number(i)), Some(r)) => r.describe(column, i.as_f64()),
        (Some(v), _) => column.stringify(v),
    }
}

/// An event's value for each grouping column, or the index of the range it is
/// in for a column grouped by range.
type GroupKey<'a> = Vec<Option<ColumnValue<'a>>>;

/// The most events a range is meant to hold.
const MAX_RANGE: usize = 10;

/// Ranges of equal size, from the smallest value up, which a column's events
/// are grouped by in place of its values when at least 90% of the values are
/// held by a single event each.
///
/// The size is the smallest which puts between 2 and [`MAX_RANGE`] events in
/// every range, or if none does, the largest which puts no more than
/// [`MAX_RANGE`] in any. Sizes are tried in steps of 1, 2 and 5 times a power
/// of ten, which keeps the bounds round.
#[derive(Debug)]
struct Ranges {
    min: f64,
    size: f64,
    /// Whether the values are times, counted in microseconds.
    is_time: bool,
}

impl Ranges {
    /// The ranges for a column's values, or `None` where it is grouped by
    /// value: where more than 10% of the groups by value -- the missing value
    /// one of them -- hold more than one event, or the column is not a number or a
    /// time. `date` is a time, but grouping it by range would give ranges of
    /// times which are drawn as dates.
    fn new<'a, 'v: 'a>(
        column: &Column,
        values: impl Iterator<Item = &'a Option<ColumnValue<'v>>>,
    ) -> Option<Ranges> {
        if *column == Column::Date {
            return None;
        }
        let mut missing = 0;
        let mut time = false;
        let mut numbers = Vec::new();
        for value in values {
            match value {
                None => missing += 1,
                Some(value) => {
                    time |= matches!(value, ColumnValue::Timestamp(_));
                    numbers.push(value.as_number()?);
                }
            }
        }
        numbers.sort_by(f64::total_cmp);
        let by_value = numbers.chunk_by(|a, b| a == b).map(<[f64]>::len);
        let (groups, singles) = by_value
            .chain((missing > 0).then_some(missing))
            .fold((0, 0), |(groups, singles), n| {
                (groups + 1, singles + usize::from(n == 1))
            });
        if singles * 10 < groups * 9 {
            return None;
        }
        let min_gap = numbers
            .windows(2)
            .map(|w| w[1] - w[0])
            .filter(|&gap| gap > 0.0)
            .min_by(f64::total_cmp)?;

        let min = numbers[0];
        let span = numbers[numbers.len() - 1] - min;
        let range_sizes = |size: f64| -> Vec<usize> {
            numbers
                .chunk_by(|a, b| ((a - min) / size).floor() == ((b - min) / size).floor())
                .map(<[f64]>::len)
                .collect()
        };
        let sizes = sizes(min_gap, span);
        let size = sizes
            .iter()
            .find(|&&s| range_sizes(s).iter().all(|n| (2..=MAX_RANGE).contains(n)))
            .or_else(|| {
                sizes
                    .iter()
                    .rev()
                    .find(|&&s| range_sizes(s).iter().all(|&n| n <= MAX_RANGE))
            })
            .copied()
            .unwrap_or(sizes[0]);
        Some(Ranges {
            min,
            size,
            is_time: time,
        })
    }

    /// Which range a value is in, counted from the first. `None` for one which
    /// is neither a number nor a time.
    fn bucket<'a>(&self, value: ColumnValue<'a>) -> Option<ColumnValue<'a>> {
        let n = value.as_number()?;
        Some(ColumnValue::Number(
            ((n - self.min) / self.size).floor().into(),
        ))
    }

    /// A range, by its index, as the filter writes one: `start..end`, the end
    /// left out. A bound is cut to four decimal places, since adding up
    /// fractional sizes leaves noise in the last digits.
    fn describe(&self, column: &Column, index: f64) -> String {
        let start = self.min + index * self.size;
        let value = |n: f64| {
            if self.is_time {
                ColumnValue::Timestamp(
                    Timestamp::from_microsecond(n as i64).unwrap_or(Timestamp::MAX),
                )
            } else {
                ColumnValue::Number(((n * 10_000.0).trunc() / 10_000.0).into())
            }
        };
        format!(
            "{}..{}",
            column.stringify(value(start)),
            column.stringify(value(start + self.size))
        )
    }
}

/// How a histogram counts one column's values: one by one or by range, as
/// `group` would. Decided once from every event on show, so that every
/// histogram in a rendering counts by the same ranges -- and pads its cells to
/// the same widths, since the tables of a tree or of groups share columns.
struct Bins {
    column: Column,
    ranges: Option<Ranges>,
    order: Order,
    /// The widest value, its colon included, and the widest count.
    widths: (usize, usize),
}

/// Range sizes in steps of 1, 2 and 5 times a power of ten, from one no
/// bigger than `smallest` up to the first which is bigger than `span`, and so
/// holds every value in one range.
fn sizes(smallest: f64, span: f64) -> Vec<f64> {
    let mut sizes = Vec::new();
    let mut exponent = smallest.log10().floor() as i32;
    loop {
        for step in [1.0, 2.0, 5.0] {
            let size = step * 10f64.powi(exponent);
            sizes.push(size);
            if size > span {
                return sizes;
            }
        }
        exponent += 1;
    }
}

/// The span at `path` among `spans` and those inside them. A path is ids, so
/// it is one span's at most.
fn span_at(model: &Model, spans: &[SpanId], path: &str) -> Option<SpanId> {
    spans.iter().find_map(|&id| {
        let span = model.span(id);
        if path == span.path {
            Some(id)
        } else if is_inside(path, &span.path, SPAN_SEPARATOR) {
            span_at(model, span.children(), path)
        } else {
            None
        }
    })
}

/// What two events next to each other have to share to be squashed.
fn squash_key(event: &Event) -> (Option<&str>, Option<&str>, Option<Level>) {
    (
        event.message().map(id_prefix),
        event.target.as_deref(),
        event.level,
    )
}

/// What the first column of a row which is `n` rows squashed starts with.
fn count_prefix(n: usize) -> String {
    format!("[{n}] ")
}

/// What rows squashed together show for one column, and whether they all
/// share it: the value they share, or the range of their values for numbers
/// and times, or else what all of them start with followed by `...`.
fn squashed_cell(column: &Column, values: &[&Option<ColumnValue>]) -> (String, bool) {
    let texts: Vec<String> = values
        .iter()
        .map(|v| {
            v.as_ref()
                .map(|v| column.stringify(v.reborrow()))
                .unwrap_or_default()
        })
        .collect();
    let (text, same) = squashed_text(&texts);
    if same {
        return (text, true);
    }

    let numbers: Option<Vec<Number>> = values
        .iter()
        .map(|v| match v {
            Some(ColumnValue::Number(n)) => Some(*n),
            _ => None,
        })
        .collect();
    if let Some(numbers) = numbers
        && let Some(min) = numbers
            .iter()
            .copied()
            .reduce(|a, b| if b < a { b } else { a })
        && let Some(max) = numbers
            .iter()
            .copied()
            .reduce(|a, b| if b > a { b } else { a })
    {
        let text = |n| column.stringify(ColumnValue::Number(n));
        return (format!("{}..={}", text(min), text(max)), false);
    }

    let times: Option<Vec<Timestamp>> = values
        .iter()
        .map(|v| match v {
            Some(ColumnValue::Timestamp(t)) => Some(*t),
            _ => None,
        })
        .collect();
    if let Some(times) = times
        && let (Some(&first), Some(&last)) = (times.iter().min(), times.iter().max())
    {
        let text = match column {
            Column::Time => time_range(first, last),
            _ => {
                let text = |t| column.stringify(ColumnValue::Timestamp(t));
                format!("{}..={}", text(first), text(last))
            }
        };
        return (text, false);
    }

    (text, false)
}

/// The text all of `texts` share, or what all of them start with followed by
/// `...`, and whether they all share it.
fn squashed_text(texts: &[String]) -> (String, bool) {
    if texts.iter().all(|t| *t == texts[0]) {
        return (texts[0].clone(), true);
    }
    let prefix = texts[1..]
        .iter()
        .fold(texts[0].as_str(), |prefix, t| common_prefix(prefix, t));
    (format!("{prefix}..."), false)
}

/// The longest start `a` and `b` share.
fn common_prefix<'a>(a: &'a str, b: &str) -> &'a str {
    let end = a
        .char_indices()
        .zip(b.chars())
        .find(|((_, x), y)| x != y)
        .map_or(a.len().min(b.len()), |((i, _), _)| i);
    &a[..end]
}

/// Every event in a span or in the spans inside it. Boxed because it recurses.
fn events_under<'a>(model: &'a Model, span: &'a Span) -> Box<dyn Iterator<Item = &'a Event> + 'a> {
    Box::new(
        own_events(model, span).chain(
            span.children()
                .iter()
                .flat_map(|&c| events_under(model, model.span(c))),
        ),
    )
}

/// The events recorded directly in a span, and not in any span inside it.
fn own_events<'a>(model: &'a Model, span: &'a Span) -> impl Iterator<Item = &'a Event> + 'a {
    span.events().iter().map(|&e| model.event(e))
}

/// The cells of rows squashed into one, `cell` giving each column's and
/// whether every row shares it, and those of `found` -- the first row's
/// marks -- which are in a cell every row shares.
fn squashed_cells(
    columns: &[Column],
    cell: impl Fn(usize, &Column) -> (String, bool),
    found: Vec<(usize, Range<usize>)>,
) -> (Vec<String>, Vec<(usize, Range<usize>)>) {
    let cells: Vec<(String, bool)> = columns
        .iter()
        .enumerate()
        .map(|(i, c)| cell(i, c))
        .collect();
    let found = found.into_iter().filter(|(i, _)| cells[*i].1).collect();
    (cells.into_iter().map(|(cell, _)| cell).collect(), found)
}

/// Whether a filter asks about a field anywhere in it.
fn asks_about_a_field(predicate: &Predicate) -> bool {
    match predicate {
        Predicate::Atom(atom) => matches!(atom, Atom::Column(Column::Field(_))),
        Predicate::Out(_) => false,
        Predicate::Not(predicate) => asks_about_a_field(predicate),
        Predicate::Binary(lhs, _, rhs) => asks_about_a_field(lhs) || asks_about_a_field(rhs),
    }
}

/// A span's row: its cells, except its time, which is the stretch from its
/// first event to its last rather than the first alone, which is what it
/// sorts by.
fn span_row(
    first: Option<Timestamp>,
    last: Option<Timestamp>,
    mut row: Vec<String>,
    columns: &[Column],
) -> Vec<String> {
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
pub(super) fn time_range(first: Timestamp, last: Timestamp) -> String {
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

/// One row for events squashed together, and where the search and
/// highlighted terms are in it: those found in the first event, in the cells
/// all of them share. With `prefix`, the first cell starts with the count.
fn squashed_row<'a, 'v: 'a>(
    columns: &[Column],
    rows: impl ExactSizeIterator<Item = &'a Vec<Option<ColumnValue<'v>>>> + Clone,
    found: Vec<(usize, Range<usize>)>,
    prefix: bool,
) -> (Vec<String>, Vec<(usize, Range<usize>)>) {
    let count = match prefix {
        true => count_prefix(rows.len()),
        false => String::new(),
    };
    let shift = count.chars().count();
    let (mut row, found) = squashed_cells(
        columns,
        |i, c| squashed_cell(c, &rows.clone().map(|r| &r[i]).collect::<Vec<_>>()),
        found,
    );
    let found = found
        .into_iter()
        .map(|(i, r)| match i {
            0 => (i, r.start + shift..r.end + shift),
            _ => (i, r),
        })
        .collect();
    if let Some(first) = row.first_mut() {
        first.insert_str(0, &count);
    }
    (row, found)
}

/// Which rows are kept: those the search keeps, and those within `context`
/// rows of one.
fn in_context(searched: &[bool], context: usize) -> Vec<bool> {
    let mut kept = vec![false; searched.len()];
    for (i, _) in searched.iter().enumerate().filter(|(_, s)| **s) {
        let end = (i + context + 1).min(searched.len());
        kept[i.saturating_sub(context)..end].fill(true);
    }
    kept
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
    let name = match column {
        Column::Field(name) => name.clone(),
        column => column.to_string(),
    };
    match state.sort.iter().find(|(c, _)| c == column) {
        Some((_, order)) => format!("{name} {}", order.indicator()),
        None => name,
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
fn stringify_row(values: &[Option<ColumnValue>], columns: &[Column]) -> Vec<String> {
    values
        .iter()
        .zip(columns)
        .map(|(v, c)| {
            v.as_ref()
                .map(|v| c.stringify(v.reborrow()))
                .unwrap_or_default()
        })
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
    pub(super) fn value<'a>(
        &self,
        event: &'a Event,
        model: &'a Model,
        equivalences: &Equivalences,
    ) -> Option<ColumnValue<'a>> {
        match self {
            Column::Date | Column::Time => event.time.map(ColumnValue::Timestamp),
            Column::Message => event
                .message()
                .map(|m| ColumnValue::String(Cow::Borrowed(m))),
            Column::Span => event
                .span
                .map(|s| ColumnValue::String(Cow::Borrowed(&model.span(s).name))),
            Column::Level => event.level.map(ColumnValue::Level),
            Column::Target => event
                .target
                .as_deref()
                .map(|s| ColumnValue::String(Cow::Borrowed(s))),
            Column::Filename => event
                .file
                .map(|f| ColumnValue::String(Cow::Borrowed(&model.file(f).name))),
            // A line is a number rather than its text so that it orders and
            // compares as one: line 9 comes before line 10, and `line > 100`
            // means what it says.
            Column::Line => event
                .line_number
                .map(|n| ColumnValue::Number(Number::Int(n.into()))),
            // Where the event was logged, as a compiler writes it: the file
            // on its own when the formatter emitted no line number, and
            // nothing at all when it emitted no file -- a line number with no
            // file to put it in is no location.
            Column::Location => event.file.map(|f| {
                let name = &model.file(f).name;
                ColumnValue::String(match event.line_number {
                    Some(line) => Cow::Owned(format!("{name}:{line}")),
                    None => Cow::Borrowed(name),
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
                .map(ColumnValue::Thread),
            Column::ThreadName => event
                .thread
                .as_ref()
                .and_then(|t| t.name.as_deref())
                .map(|name| ColumnValue::String(Cow::Borrowed(name))),
            // A thread with a name but no id has nothing here, and one with an
            // id the formatter spelled in some way `ThreadId(..)` does not
            // cover has nothing either; see `parse_thread_id`.
            Column::ThreadId => event
                .thread
                .as_ref()
                .and_then(|t| t.id)
                .map(|id| ColumnValue::Number(id.into())),
            // Whatever the log line put under that name, as whichever kind of
            // value it turned out to be: a number compares and orders as one,
            // and everything else is read as the text it is drawn with.
            Column::Field(name) => equivalences.field(&event.fields, name).map(field_value),
        }
    }

    /// A span's value for a column, where it has one of its own: its name,
    /// its fields, and the time of its first event for when it started --
    /// tracing's JSON records no opening, so that is as near as there is.
    pub(super) fn span_value<'a>(
        &self,
        span: &'a Span,
        equivalences: &Equivalences,
    ) -> Option<ColumnValue<'a>> {
        match self {
            Column::Date | Column::Time => span.first_time().map(ColumnValue::Timestamp),
            Column::Span => Some(ColumnValue::String(Cow::Borrowed(&span.name))),
            Column::Field(name) => equivalences.field(&span.fields, name).map(field_value),
            _ => None,
        }
    }

    /// The text a value of this column is drawn as: the value's own, except
    /// that a timestamp is a date in the `date` column.
    pub(super) fn stringify(&self, value: ColumnValue) -> String {
        self.text(value).into_owned()
    }

    /// [`Column::stringify`], borrowing the text of a value which has some.
    pub(super) fn text<'a>(&self, value: ColumnValue<'a>) -> Cow<'a, str> {
        match (self, value) {
            (Column::Date, ColumnValue::Timestamp(t)) => Cow::Owned(t.strftime("%F").to_string()),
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
pub(super) fn field_value(value: &Value) -> ColumnValue<'_> {
    match value {
        Value::Int(i) => ColumnValue::Number(Number::Int(*i)),
        Value::Float(x) => ColumnValue::Number((*x).into()),
        Value::String(s) => ColumnValue::String(Cow::Borrowed(s)),
        value => ColumnValue::String(Cow::Owned(value.to_string())),
    }
}

/// What a column holds for one event or span, borrowed from it where it can
/// be: a table reads one of these for every column of every event.
#[derive(Debug, PartialEq, PartialOrd)]
pub(super) enum ColumnValue<'a> {
    Timestamp(Timestamp),
    String(Cow<'a, str>),
    Level(Level),
    Number(Number),
    Thread(&'a Thread),
}

impl ColumnValue<'_> {
    /// The same value, borrowed from this one.
    pub(super) fn reborrow(&self) -> ColumnValue<'_> {
        match self {
            ColumnValue::Timestamp(t) => ColumnValue::Timestamp(*t),
            ColumnValue::String(s) => ColumnValue::String(Cow::Borrowed(s)),
            ColumnValue::Level(l) => ColumnValue::Level(*l),
            ColumnValue::Number(n) => ColumnValue::Number(*n),
            ColumnValue::Thread(t) => ColumnValue::Thread(t),
        }
    }

    /// A number, or a time as microseconds, for what reads a column of either
    /// as numbers: grouping by range, and picking outliers.
    pub(super) fn as_number(&self) -> Option<f64> {
        match self {
            ColumnValue::Number(n) => Some(n.as_f64()),
            ColumnValue::Timestamp(t) => Some(t.as_microsecond() as f64),
            _ => None,
        }
    }
}

impl<'a> ColumnValue<'a> {
    /// The text the value is drawn as, a timestamp as the time of day.
    ///
    /// Read off the value rather than the column, so that a field, which is
    /// whichever kind the log line made it, reads as what it was given.
    pub(super) fn text(self) -> Cow<'a, str> {
        Cow::Owned(match self {
            ColumnValue::Timestamp(t) => t.strftime("%T.%6f").to_string(),
            ColumnValue::String(s) => return s,
            ColumnValue::Level(l) => l.to_string(),
            ColumnValue::Number(n) => n.to_string(),
            // A thread is drawn by its name, which is what a person reading
            // the log knows it as; the id is what is left when there is no
            // name. `Column::value` keeps no thread which has neither half.
            ColumnValue::Thread(t) => t.label().unwrap_or_default(),
        })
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
            search_context: 0,
            highlight: None,
            view: ViewMode::Events,
            histogram: false,
            squash: crate::session::Squash::default(),
            equivalences: Default::default(),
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
    fn a_field_column_is_headed_by_the_field_s_name() {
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

        assert_eq!(data.headers, ["count", "route", "nonesuch"]);
        // A field no event carries is an empty cell, the way any other
        // column with nothing in it is.
        assert_eq!(data.table().rows, [["3", "/api", ""], ["", "", ""]]);
    }

    #[test]
    fn a_field_column_reads_and_sorts_by_an_equivalent_field() {
        let model = Model::from_lines([
            r#"{"fields":{"message":"a","user":"x","user_id":"y"}}"#,
            r#"{"fields":{"message":"b","user_id":"w"}}"#,
            r#"{"fields":{"message":"c","req.user":"z"}}"#,
        ]);
        let user = Column::Field("user".to_owned());
        let mut state = State {
            columns: vec![Column::Message, user.clone()],
            sort: vec![(user, Order::Ascending)],
            view: ViewMode::Events,
            ..State::default()
        };
        state
            .equivalences
            .add_pair("user".to_owned(), "user_id".to_owned())
            .unwrap();
        state.equivalences.add_projection("req".to_owned()).unwrap();

        // `a` has both spellings, and shows the strict one.
        let data = Cache::new().render(&model, &state);
        assert_eq!(data.table().rows, [["b", "w"], ["a", "x"], ["c", "z"]]);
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
    fn a_model_which_has_moved_on_drops_the_renderings_of_what_it_was() {
        let mut cache = Cache::new();
        let sorted = State {
            sort: vec![(Column::Message, Order::Descending)],
            ..State::default()
        };
        let one = Model::from_lines([FIRST_READ]);
        cache.render(&one, &State::default());
        cache.render(&one, &sorted);
        assert_eq!(cache.entries.len(), 2);
        // The same events read again are the same model.
        cache.render(&Model::from_lines([FIRST_READ]), &sorted);
        assert_eq!(cache.entries.len(), 2);

        let two = Model::from_lines([FIRST_READ, SECOND_READ]);
        let state = State {
            view: ViewMode::Events,
            ..State::default()
        };
        assert_eq!(cache.render(&two, &state).table().rows.len(), 2);
        assert_eq!(cache.entries.len(), 1);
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
        let state = State {
            view: ViewMode::Events,
            ..State::default()
        };
        let mut cache = Cache::new();
        let rendered = cache.render(&model, &state);

        let found = cache.get(hash(&state)).expect("the rendering was not kept");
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
            view: ViewMode::Events,
            histogram: false,
            squash: crate::session::Squash::default(),
            search: Some(term.to_owned()),
            search_context: 0,
            equivalences: Default::default(),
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
                view: ViewMode::Events,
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

    /// The messages of a model's events, searched for `term` with `context`
    /// and sorted by message.
    fn in_context(messages: &[&str], term: &str, context: usize) -> Vec<String> {
        let lines = messages
            .iter()
            .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}"}}}}"#));
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Message, Order::Ascending)],
            search: Some(term.to_owned()),
            search_context: context,
            view: ViewMode::Events,
            ..State::default()
        };
        column(&Cache::new().render(&Model::from_lines(lines), &state))
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[test]
    fn a_search_with_context_keeps_the_rows_around_each_one_it_finds() {
        // Read out of order, so context counted in the order events were
        // read would keep the wrong ones; `c` and `g` are each two from a
        // find, and `a` and `i` past the ends of the table.
        let messages = ["h", "b", "d x", "a", "f", "c", "g", "e x", "i"];
        assert_eq!(
            in_context(&messages, "x", 1),
            ["c", "d x", "e x", "f"].map(str::to_owned)
        );
        assert_eq!(
            in_context(&messages, "x", 0),
            ["d x", "e x"].map(str::to_owned)
        );
        assert_eq!(in_context(&messages, "x", 100).len(), messages.len());
        assert!(in_context(&messages, "z", 1).is_empty());
    }

    #[test]
    fn rows_in_the_context_of_two_finds_are_shown_once() {
        // `c` is two rows from each find, and `a` and `e` are each in one
        // find's context and past the end of the table in the other's.
        assert_eq!(
            in_context(&["a", "b x", "c", "d x", "e"], "x", 2),
            ["a", "b x", "c", "d x", "e"].map(str::to_owned)
        );
    }

    /// An event with a level and a message.
    fn leveled(level: &str, message: &str) -> String {
        format!(r#"{{"level":"{level}","fields":{{"message":"{message}"}}}}"#)
    }

    /// The model the context tests below group and filter: `c x` and `d x`
    /// are found, `b` is next to `c x` in message order at another level, and
    /// nothing at `warn` is found.
    fn leveled_model() -> Model {
        Model::from_lines([
            leveled("INFO", "a"),
            leveled("WARN", "b"),
            leveled("INFO", "c x"),
            leveled("ERROR", "d x"),
            leveled("INFO", "e"),
            leveled("INFO", "f"),
        ])
    }

    /// A search for `x` with a context of `context`, sorted by message.
    fn searched_with_context(view: ViewMode, filter: Option<&str>, context: usize) -> Data {
        let model = leveled_model();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Message, Order::Ascending)],
            filter: filter.map(|f| {
                Predicate::parse(&crate::cmd::args::parse_args(f).unwrap(), &model).unwrap()
            }),
            search: Some("x".to_owned()),
            search_context: context,
            view,
            ..State::default()
        };
        Cache::new().render(&model, &state)
    }

    #[test]
    fn context_never_shows_an_event_the_filter_leaves_out() {
        // Context is only ever what would be shown with no search at all.
        let data = searched_with_context(ViewMode::Events, Some("level == info"), 5);
        assert_eq!(column(&data), ["a", "c x", "e", "f"]);
    }

    #[test]
    fn grouped_context_comes_from_inside_the_group_and_makes_no_group_of_its_own() {
        let data = searched_with_context(ViewMode::Grouped(vec![Column::Level]), None, 1);
        let DataKind::Grouped(groups) = data.kind else {
            panic!("not grouped: {:?}", data.kind);
        };
        let groups: Vec<(&str, Vec<&str>)> = groups
            .iter()
            .map(|(d, t)| {
                (
                    d[0].as_str(),
                    t.rows.iter().map(|r| r[0].as_str()).collect(),
                )
            })
            .collect();
        assert_eq!(
            groups,
            [
                ("level = info", vec!["a", "c x", "e"]),
                ("level = error", vec!["d x"])
            ]
        );
    }

    #[test]
    fn a_search_with_context_keeps_each_span_s_context_inside_it() {
        // `a` before `x` in time but in another span, so it is not context.
        let model = Model::from_lines([
            spanned(1, "a", &[("other", 1)]),
            spanned(2, "w", &[("run", 1)]),
            spanned(3, "x", &[("run", 1)]),
            spanned(4, "y", &[("run", 1)]),
            spanned(5, "z", &[("run", 1)]),
        ]);
        let state = State {
            search: Some("x".to_owned()),
            search_context: 1,
            ..State::default()
        };
        let tree = spans_view(&model, state);
        assert_eq!(outlines(&tree), [r#"run["w", "x", "y"][]"#]);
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
            histogram: false,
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
    fn a_column_a_sort_line_required_leaves_out_the_spans_a_filter_would() {
        let required = |columns: &[Column]| {
            let state = State {
                sort_filters: columns.to_vec(),
                ..State::default()
            };
            outlines(&spans_view(&fielded(), state))
        };
        // The spans which carry a `method` are kept without their events,
        // which have no `method` of their own to be sorted by.
        let method = Column::Field("method".to_owned());
        let kept = [
            r#"request[][handler[][]]"#,
            r#"request[][handler[][db[][]]]"#,
            r#"startup["d"][]"#,
        ];
        assert_eq!(required(std::slice::from_ref(&method)), kept);
        // No span has a file, and nor has any event here.
        assert!(required(&[Column::Filename]).is_empty());
        assert!(required(&[method, Column::Field("nonesuch".to_owned())]).is_empty());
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
    fn a_filter_on_what_only_an_event_has_leaves_out_the_spans_it_empties() {
        // No span has a message, so only the spans around `d` are kept.
        let tree = filtered_spans("message == d");
        assert_eq!(outlines(&tree), [r#"startup["d"][]"#]);
    }

    #[test]
    fn the_events_view_reads_only_an_events_own_fields() {
        // Its table has no spans for an event to be drawn inside.
        let args = crate::cmd::args::parse_args("field(method)").unwrap();
        let state = State {
            columns: vec![Column::Message],
            filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
            view: ViewMode::Events,
            ..State::default()
        };
        let data = Cache::new().render(&fielded(), &state);
        assert_eq!(column(&data), ["d"]);
    }

    #[test]
    fn a_spans_view_is_empty_when_the_filter_leaves_no_event() {
        // A filter is read against events alone, so a span it would pass
        // has nothing to keep it.
        let empty = |filter: &str, lines: Vec<String>| {
            let args = crate::cmd::args::parse_args(filter).unwrap();
            let state = State {
                columns: vec![Column::Message],
                view: ViewMode::Spans,
                histogram: false,
                filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
                ..State::default()
            };
            Cache::new()
                .render(&Model::from_lines(lines), &state)
                .is_empty_table()
        };
        let lines = || vec![spanned(1, "a", &[("outer", 1)])];
        assert!(empty("message == nothing", lines()));
        assert!(empty("!(message == a)", lines()));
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
        let rows: Vec<&str> = tree.root.rows().map(|r| r[0].as_str()).collect();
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

    /// A group's description and its rows.
    type Group = (Vec<String>, Vec<Vec<String>>);

    /// The groups the grouped view renders `model` to, each as its description
    /// and its rows.
    fn grouped_view(
        model: &Model,
        group_by: &[Column],
        columns: &[Column],
        sort: &[(Column, Order)],
    ) -> (Vec<String>, Vec<Group>) {
        let state = State {
            columns: columns.to_vec(),
            sort: sort.to_vec(),
            view: ViewMode::Grouped(group_by.to_vec()),
            ..State::default()
        };
        let data = Cache::new().render(model, &state);
        let DataKind::Grouped(groups) = data.kind else {
            panic!("not grouped: {:?}", data.kind);
        };
        let groups = groups
            .into_iter()
            .map(|(description, table)| (description, table.rows.clone()))
            .collect();
        (data.headers, groups)
    }

    /// An event with a message and, where there is one, a `count` field.
    fn counted(message: &str, count: Option<f64>) -> String {
        match count {
            Some(count) => {
                format!(r#"{{"level":"INFO","fields":{{"message":"{message}","count":{count}}}}}"#)
            }
            None => format!(r#"{{"level":"INFO","fields":{{"message":"{message}"}}}}"#),
        }
    }

    /// One group's description and its messages, for the tests which show
    /// only the message.
    fn messages(groups: Vec<Group>) -> Vec<(Vec<String>, Vec<String>)> {
        groups
            .into_iter()
            .map(|(d, rows)| (d, rows.into_iter().map(|r| r[0].clone()).collect()))
            .collect()
    }

    fn group(description: &[&str], messages: &[&str]) -> (Vec<String>, Vec<String>) {
        (
            description.iter().map(|s| s.to_string()).collect(),
            messages.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn events_are_grouped_by_value_and_sorted_within_each_group() {
        const WARN: &str = r#"{"level":"WARN","fields":{"message":"d"}}"#;
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, WARN, MINIMAL]);
        let (headers, groups) = grouped_view(
            &model,
            &[Column::Level],
            &[Column::Level, Column::Message],
            &[(Column::Message, Order::Ascending)],
        );

        // The column grouped by is the same in every row, so is left out.
        assert_eq!(headers, ["message ▲"]);
        assert_eq!(
            messages(groups),
            [
                group(&["level = debug"], &["b"]),
                group(&["level = info"], &["c", "minimal"]),
                group(&["level = warn"], &["d"]),
                group(&["level = error"], &["a"]),
            ]
        );
    }

    #[test]
    fn events_are_grouped_by_every_column_at_once() {
        let model = Model::from_lines([
            counted("a", Some(1.0)),
            counted("b", Some(2.0)),
            counted("c", Some(1.0)),
            r#"{"level":"WARN","fields":{"message":"e","count":1}}"#.to_owned(),
        ]);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Level, Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        assert_eq!(
            messages(groups),
            [
                group(&["level = info", "field(count) = 1"], &["a", "c"]),
                group(&["level = info", "field(count) = 2"], &["b"]),
                group(&["level = warn", "field(count) = 1"], &["e"]),
            ]
        );
    }

    #[test]
    fn the_filter_is_applied_before_grouping() {
        // A group the filter leaves nothing in is not there at all.
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let state = State {
            columns: vec![Column::Message],
            filter: Some(
                Predicate::parse(
                    &crate::cmd::args::parse_args("level >= info").unwrap(),
                    &model,
                )
                .unwrap(),
            ),
            view: ViewMode::Grouped(vec![Column::Level]),
            ..State::default()
        };
        let DataKind::Grouped(groups) = Cache::new().render(&model, &state).kind else {
            panic!("not grouped");
        };
        let descriptions: Vec<_> = groups.iter().map(|(d, _)| d[0].as_str()).collect();
        assert_eq!(descriptions, ["level = info", "level = error"]);
    }

    #[test]
    fn groups_follow_a_descending_sort_of_the_grouping_column() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Level],
            &[Column::Message],
            &[(Column::Level, Order::Descending)],
        );
        let descriptions: Vec<_> = groups.iter().map(|(d, _)| d[0].as_str()).collect();
        assert_eq!(
            descriptions,
            ["level = error", "level = info", "level = debug"]
        );
    }

    #[test]
    fn events_without_a_value_are_a_group_of_their_own_first() {
        let model = Model::from_lines([
            counted("a", Some(1.0)),
            counted("b", None),
            counted("c", Some(1.0)),
            counted("d", None),
        ]);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        assert_eq!(
            messages(groups),
            [
                group(&["field(count) = "], &["b", "d"]),
                group(&["field(count) = 1"], &["a", "c"]),
            ]
        );
    }

    #[test]
    fn distinct_numbers_are_grouped_by_the_smallest_range_holding_two_to_ten() {
        // A size of 2 leaves 25 alone in the last range, so it is 5.
        let lines: Vec<String> = (1..=25)
            .map(|n| counted(&n.to_string(), Some(n as f64)))
            .collect();
        let model = Model::from_lines(lines);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        let descriptions: Vec<_> = groups.iter().map(|(d, _)| d[0].as_str()).collect();
        assert_eq!(
            descriptions,
            [
                "field(count) = 1..6",
                "field(count) = 6..11",
                "field(count) = 11..16",
                "field(count) = 16..21",
                "field(count) = 21..26",
            ]
        );
        assert_eq!(groups[0].1.len(), 5);
    }

    #[test]
    fn without_a_size_holding_two_to_ten_the_largest_holding_at_most_ten_is_used() {
        // The outlier is alone in its range at any size which does not put
        // more than ten in the first.
        let lines: Vec<String> = (0..=10)
            .chain([1000])
            .map(|n| counted(&n.to_string(), Some(n as f64)))
            .collect();
        let model = Model::from_lines(lines);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        let sizes: Vec<_> = groups
            .iter()
            .map(|(d, rows)| (d[0].as_str(), rows.len()))
            .collect();
        assert_eq!(
            sizes,
            [
                ("field(count) = 0..10", 10),
                ("field(count) = 10..20", 1),
                ("field(count) = 1000..1010", 1),
            ]
        );
    }

    #[test]
    fn a_fractional_range_is_described_to_four_decimal_places() {
        // `0.1 + 0.05` is `0.15000000000000002` as a float.
        let lines: Vec<String> = [0.1, 0.15, 0.4, 0.45]
            .into_iter()
            .map(|n| counted(&n.to_string(), Some(n)))
            .collect();
        let model = Model::from_lines(lines);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        let descriptions: Vec<_> = groups.iter().map(|(d, _)| d[0].as_str()).collect();
        assert_eq!(
            descriptions,
            ["field(count) = 0.1..0.15", "field(count) = 0.4..0.45"]
        );
    }

    #[test]
    fn numbers_are_grouped_by_range_when_nine_in_ten_values_are_held_by_one_event() {
        // Ten values, one of them shared: exactly nine in ten are alone.
        let lines: Vec<String> = (1..=10)
            .chain([1])
            .map(|n| counted(&n.to_string(), Some(n as f64)))
            .collect();
        let model = Model::from_lines(lines);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        let descriptions: Vec<_> = groups.iter().map(|(d, _)| d[0].as_str()).collect();
        assert_eq!(
            descriptions,
            [
                "field(count) = 1..3",
                "field(count) = 3..5",
                "field(count) = 5..7",
                "field(count) = 7..9",
                "field(count) = 9..11",
            ]
        );
    }

    #[test]
    fn numbers_are_grouped_by_value_when_more_than_one_in_ten_values_are_shared() {
        // Two of nine values are shared -- the missing value one of them.
        let lines: Vec<String> = (1..=8)
            .map(|n| counted(&n.to_string(), Some(n as f64)))
            .chain([
                counted("a", Some(1.0)),
                counted("b", None),
                counted("c", None),
            ])
            .collect();
        let model = Model::from_lines(lines);
        let (_, groups) = grouped_view(
            &model,
            &[Column::Field("count".to_owned())],
            &[Column::Message],
            &[],
        );
        assert_eq!(groups.len(), 9);
    }

    #[test]
    fn distinct_times_are_grouped_by_range() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ]);
        let (_, groups) = grouped_view(&model, &[Column::Time], &[Column::Message], &[]);
        assert_eq!(
            messages(groups),
            [group(
                &["time = 07:04:38.000001..07:04:38.000006"],
                &["c", "a", "b"]
            )]
        );
    }

    #[test]
    fn a_value_which_is_no_number_is_in_no_range_of_what_a_search_keeps() {
        // The ranges are of what the search keeps, so the text in `x` is no
        // reason not to have them, but is in none of them.
        let model = Model::from_lines([
            r#"{"fields":{"message":"hit","x":1}}"#,
            r#"{"fields":{"message":"hit","x":2}}"#,
            r#"{"fields":{"message":"other","x":"abc"}}"#,
        ]);
        let state = State {
            columns: vec![Column::Message],
            search: Some("hit".to_owned()),
            search_context: 1,
            view: ViewMode::Grouped(vec![Column::Field("x".to_owned())]),
            ..State::default()
        };
        let DataKind::Grouped(groups) = Cache::new().render(&model, &state).kind else {
            panic!("not grouped");
        };
        let [(description, table)] = &groups[..] else {
            panic!("not one group: {groups:?}");
        };
        assert_eq!(description, &["field(x) = 1..3"]);
        assert_eq!(table.rows, [["hit"], ["hit"]]);
    }

    #[test]
    fn distinct_values_which_are_not_numbers_are_not_grouped_by_range() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ]);
        let (_, groups) = grouped_view(&model, &[Column::Message], &[Column::Level], &[]);
        assert_eq!(
            groups,
            [
                (
                    vec!["message = a".to_owned()],
                    vec![vec!["error".to_owned()]]
                ),
                (
                    vec!["message = c".to_owned()],
                    vec![vec!["info".to_owned()]]
                ),
            ]
        );
    }

    /// What `state` renders `model` to as a histogram.
    fn histogram_of(model: &Model, state: State) -> Data {
        Cache::new().render(
            model,
            &State {
                histogram: true,
                sort: Vec::new(),
                ..state
            },
        )
    }

    #[test]
    fn a_histogram_counts_each_value_of_each_column_with_the_count_on_the_right() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
        let data = histogram_of(
            &model,
            State {
                columns: vec![Column::Time, Column::Level, Column::Message],
                view: ViewMode::Events,
                ..State::default()
            },
        );
        // Nearly every time is a different one, so they are not counted.
        assert_eq!(data.headers, ["level", "message"]);
        assert_eq!(
            data.table().rows,
            [
                ["debug: 1", "a:       1"],
                ["info:  2", "b:       1"],
                ["error: 1", "c:       1"],
                ["", "minimal: 1"],
            ]
        );
    }

    #[test]
    fn a_histogram_counts_by_range_as_group_does_and_counts_what_is_missing() {
        let lines = (0..20)
            .map(|i| counted("a", Some(f64::from(i))))
            .chain([counted("a", None)]);
        let data = histogram_of(
            &Model::from_lines(lines),
            State {
                columns: vec![Column::Field("count".to_owned())],
                view: ViewMode::Events,
                ..State::default()
            },
        );
        let rows = &data.table().rows;
        assert_eq!(rows.len(), 11);
        assert_eq!(rows[0], [":       1"]);
        assert_eq!(rows[1], ["0..2:   2"]);
        assert_eq!(rows[10], ["18..20: 2"]);
    }

    #[test]
    fn a_histogram_of_groups_counts_each_group_to_the_same_widths() {
        let model = Model::from_lines([FIRST_READ, SECOND_READ, THIRD_READ, MINIMAL]);
        let data = histogram_of(
            &model,
            State {
                columns: vec![Column::Level, Column::Message],
                view: ViewMode::Grouped(vec![Column::Level]),
                ..State::default()
            },
        );
        let DataKind::Grouped(groups) = data.kind else {
            panic!("not grouped: {:?}", data.kind);
        };
        let rows: Vec<_> = groups.iter().map(|(_, t)| t.rows.clone()).collect();
        // Padded to the widest value of any group, since the groups are
        // drawn under one set of columns.
        assert_eq!(
            rows,
            [
                vec![vec!["b:       1"]],
                vec![vec!["c:       1"], vec!["minimal: 1"]],
                vec![vec!["a:       1"]],
            ]
        );
    }

    #[test]
    fn a_span_s_histogram_counts_every_event_inside_it_however_deep() {
        let model = Model::from_lines([
            spanned(1, "x", &[("a", 1)]),
            spanned(2, "x", &[("a", 1), ("b", 1)]),
            spanned(3, "y", &[("a", 1), ("b", 1)]),
        ]);
        let tree = spans_view(
            &model,
            State {
                histogram: true,
                ..State::default()
            },
        );
        assert_eq!(
            outlines(&tree),
            [r#"a["x: 2", "y: 1"][b["x: 1", "y: 1"][]]"#]
        );
        // The root holds every event there is.
        assert_eq!(tree.root.events.rows, [["x: 2"], ["y: 1"]]);
    }

    #[test]
    fn a_span_keeps_its_time_range_in_a_histogram_but_its_counts_have_no_time() {
        let model = Model::from_lines([spanned(1, "x", &[("a", 1)]), spanned(2, "y", &[("a", 1)])]);
        let state = State {
            columns: vec![Column::Date, Column::Time, Column::Message],
            view: ViewMode::Spans,
            histogram: true,
            ..State::default()
        };
        let data = Cache::new().render(&model, &state);
        assert_eq!(data.headers, ["time ▲", "message"]);
        let DataKind::Tree(tree) = data.kind else {
            panic!("not a tree");
        };
        let a = &tree.root.children[0];
        assert_eq!(a.row, ["07:04:38.000001-000002", ""]);
        assert_eq!(a.events.rows, [["", "x: 1"], ["", "y: 1"]]);
    }

    /// An event at a time, at a level, with a message and a `count`.
    fn squashable(micros: u32, level: &str, message: &str, count: u32) -> String {
        format!(
            r#"{{"timestamp":"2026-08-24T07:04:38.{micros:06}Z","level":"{level}","fields":{{"message":"{message}","count":{count}}}}}"#
        )
    }

    fn squashed_state(view: ViewMode, events: bool, spans: bool) -> State {
        State {
            columns: vec![
                Column::Time,
                Column::Message,
                Column::Field("count".to_owned()),
            ],
            view,
            squash: crate::session::Squash {
                events,
                spans,
                unsquashed: Vec::new(),
            },
            ..State::default()
        }
    }

    #[test]
    fn adjacent_events_alike_are_squashed_into_one_row() {
        let model = Model::from_lines([
            squashable(1, "INFO", "request 1", 1),
            squashable(2, "INFO", "request 2", 5),
            squashable(3, "INFO", "request 3", 3),
            squashable(4, "INFO", "reply", 2),
            // Another level breaks the run.
            squashable(5, "WARN", "reply", 2),
            // A message shorter than the prefix has to be the whole of it.
            squashable(6, "WARN", "rep", 2),
            squashable(7, "INFO", "request 4", 4),
        ]);
        let data = Cache::new().render(&model, &squashed_state(ViewMode::Events, true, true));
        assert_eq!(
            data.table().rows,
            [
                ["[3] 07:04:38.000001-000003", "request ...", "1..=5"],
                ["07:04:38.000004", "reply", "2"],
                ["07:04:38.000005", "reply", "2"],
                ["07:04:38.000006", "rep", "2"],
                ["07:04:38.000007", "request 4", "4"],
            ]
        );
        assert_eq!(data.table().ids.len(), data.table().rows.len());

        let data = Cache::new().render(&model, &squashed_state(ViewMode::Events, false, true));
        assert_eq!(data.table().rows.len(), 7);
    }

    #[test]
    fn a_squashed_cell_with_nothing_shared_is_an_ellipsis() {
        let thread = |micros: u32, name: &str| {
            format!(
                r#"{{"timestamp":"2026-08-24T07:04:38.{micros:06}Z","level":"INFO","threadName":"{name}","fields":{{"message":"tick"}}}}"#
            )
        };
        let model = Model::from_lines([thread(1, "alpha"), thread(2, "beta")]);
        let state = State {
            columns: vec![Column::Message, Column::ThreadName],
            ..squashed_state(ViewMode::Events, true, false)
        };
        let data = Cache::new().render(&model, &state);
        assert_eq!(data.table().rows, [["[2] tick", "..."]]);
    }

    #[test]
    fn events_are_squashed_within_each_group() {
        let model = Model::from_lines([
            squashable(1, "INFO", "request 1", 1),
            squashable(2, "INFO", "request 2", 1),
            squashable(3, "INFO", "request 3", 2),
        ]);
        let state = squashed_state(
            ViewMode::Grouped(vec![Column::Field("count".to_owned())]),
            true,
            true,
        );
        let DataKind::Grouped(groups) = Cache::new().render(&model, &state).kind else {
            panic!("not grouped");
        };
        let rows: Vec<_> = groups.iter().map(|(_, t)| t.rows.clone()).collect();
        assert_eq!(
            rows,
            [
                vec![vec!["[2] 07:04:38.000001-000002", "request ..."]],
                vec![vec!["07:04:38.000003", "request 3"]],
            ]
        );
    }

    #[test]
    fn adjacent_sibling_spans_alike_are_squashed_with_what_is_inside_them() {
        // The `query` spans are inside different spans until those are
        // squashed, which puts them next to each other to be squashed too.
        let model = Model::from_lines([
            spanned(1, "a1", &[("connection-a", 1)]),
            spanned(2, "querying 1", &[("connection-a", 1), ("query", 1)]),
            spanned(3, "b1", &[("connection-b", 1)]),
            spanned(4, "querying 2", &[("connection-b", 1), ("query", 2)]),
            spanned(5, "o1", &[("other", 1)]),
        ]);
        let squash = |events, spans| State {
            squash: crate::session::Squash {
                events,
                spans,
                unsquashed: Vec::new(),
            },
            ..State::default()
        };

        let tree = spans_view(&model, squash(false, true));
        assert_eq!(
            outlines(&tree),
            [
                r#"[2] connection-...["a1", "b1"][[2] query["querying 1", "querying 2"][]]"#,
                r#"other["o1"][]"#,
            ]
        );
        assert_eq!(tree.root.children[0].count, 6);

        // Counted in events, not in the rows they are squashed into.
        let tree = spans_view(&model, squash(true, true));
        let query = &tree.root.children[0].children[0];
        assert_eq!(query.events.rows.len(), 1);
        assert_eq!(query.events.events(), 2);
        // The count is drawn in the tree column, not in the row.
        assert_eq!(query.events.counts, [2]);
        assert_eq!(query.events.rows, [["querying ..."]]);

        let tree = spans_view(&model, squash(true, false));
        assert_eq!(tree.root.children.len(), 3);

        // Times as a span's are, from the first event to the last.
        let state = squashed_state(ViewMode::Spans, false, true);
        let DataKind::Tree(tree) = Cache::new().render(&model, &state).kind else {
            panic!("not a tree");
        };
        assert_eq!(tree.root.children[0].row[0], "07:04:38.000001-000004");
    }
}
