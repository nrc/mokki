use std::{
    borrow::Cow,
    cmp::Ordering,
    collections::{HashMap, HashSet},
    fmt, ptr,
};

use crate::{
    cmd::{
        Column,
        args::Symbol,
        predicate::{Atom, Out, Predicate},
    },
    data::{
        display::{ColumnValue, field_value},
        equivalence::Equivalences,
        json::Level,
        model::{Event, Model, SPAN_SEPARATOR, Span, Value, parse_timestamp},
        number::Number,
    },
    session::{State, tree::is_inside},
};

/// Whether an event is drawn, and if it is, where the search and highlighted
/// terms were found in it: `None` for an event left out, and no places at all
/// for one shown with no term to find in it. `filter` is the state's own,
/// read once for every event rather than again for each.
///
/// The filter, the columns a `sort` line required and the search term narrow
/// the table for reasons of their own, so an event has to pass all of them
/// rather than any one.
///
/// The filter and the required columns are read one after the other rather
/// than as the one predicate [`State::filter_predicate`] puts them into: this
/// runs for every event, and that builds a predicate to do it.
///
/// `nested` says whether the event is drawn inside its spans, as the spans
/// view draws it, which is where the filter reads their fields as its own;
/// see [`Subject::Nested`].
pub(super) fn shown(
    model: &Model,
    event: &Event,
    nested: bool,
    state: &State,
    filter: Option<&Filter>,
) -> Option<Vec<Found>> {
    let (searched, found) = filtered(model, event, nested, state, filter)?;
    searched.then_some(found)
}

/// Whether an event passes the filter and the columns a `sort` line required,
/// and if it does, whether the search keeps it and where the terms were found:
/// [`shown`] before the search has its say, for a table which also shows the
/// events around those the search keeps.
pub(super) fn filtered(
    model: &Model,
    event: &Event,
    nested: bool,
    state: &State,
    filter: Option<&Filter>,
) -> Option<(bool, Vec<Found>)> {
    let subject = match nested {
        true => Subject::Nested(event),
        false => Subject::Event(event),
    };
    if let Some(filter) = filter
        && !passes(model, subject, filter)
    {
        return None;
    }

    // A required column is the atomic-column test written out: the event has
    // to have something there.
    if state
        .sort_filters
        .iter()
        .any(|c| c.value(event, model, &state.equivalences).is_none())
    {
        return None;
    }

    Some(found(state, |term| {
        find_text(model, event, term, &state.equivalences)
    }))
}

/// Whether a span is kept by the search term, and where the search and
/// highlighted terms were found in it.
///
/// Unlike [`shown`], the places are given for a span the search does not
/// keep: it may still be kept for something inside it, and is marked where
/// the terms are in it all the same. Only the span's own columns and fields
/// are searched, not those of the spans it is inside, which are searched as
/// spans of their own.
pub(super) fn span_found(span: &Span, state: &State) -> (bool, Vec<Found>) {
    found(state, |term| {
        find_in(
            term,
            |c| c.span_value(span, &state.equivalences),
            &span.fields,
        )
    })
}

/// Whether the search term keeps something, and where it and the
/// highlighted term were found in it, `find` being where a term is found.
fn found(state: &State, find: impl Fn(&str) -> Vec<Found>) -> (bool, Vec<Found>) {
    let mut found = state.search.as_deref().map(&find).unwrap_or_default();
    // A term of no text is in everything and nowhere in particular, so there
    // is nothing to find and nothing to leave out.
    let searched = state
        .search
        .as_ref()
        .is_none_or(|term| term.is_empty() || !found.is_empty());

    // Only marked: a highlighted term leaves everything where it was.
    if let Some(term) = &state.highlight {
        found.extend(find(term));
    }
    (searched, found)
}

/// Where a search or highlighted term was found in an event, which is where
/// the table draws it in bold.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Found {
    /// The column whose text holds the term.
    pub column: Column,
    /// Where the term starts in that column's text, counted in characters
    /// rather than bytes so that it lines up with the cell as it is drawn.
    pub position: usize,
    /// How long the term is, in characters: the search and highlighted terms
    /// are found in one event, so a place has to say which of them it is.
    pub length: usize,
}

/// Every place `term` is found in an event, which is what `search` keeps an
/// event for and what `highlight` marks in it.
///
/// Every one of them rather than the first: a term can be in more than one
/// column, and more than once in one of them, and every one of those is
/// drawn in bold.
///
/// A column is read as the text it is drawn with, as `>>` reads it, so
/// `09:00` finds an hour of events. Every column is searched, not only the
/// displayed ones, and so is every field the event carries, whether or not a
/// `field(..)` column has been asked for: which columns are on show is how
/// the table is read, not what the events are. A column and a field which
/// hold the same text -- `message` and `field(message)` -- are each found in,
/// since either of them may be the one on the screen.
///
/// In order: the columns as they are listed, then the fields as the log line
/// wrote them, and each of those left to right.
fn find_text(model: &Model, event: &Event, term: &str, equivalences: &Equivalences) -> Vec<Found> {
    find_in(term, |c| c.value(event, model, equivalences), &event.fields)
}

/// Every place `term` is found in anything with columns and fields, an event
/// or a span: `value` reads its value for a column, and `fields` are the
/// fields as the log line wrote them. See [`find_text`].
fn find_in<'a>(
    term: &str,
    value: impl Fn(&Column) -> Option<ColumnValue<'a>>,
    fields: &Result<Vec<(String, Value)>, String>,
) -> Vec<Found> {
    // Every position in every text would be a match, which is no use to
    // anything; `found` keeps the event without asking.
    if term.is_empty() {
        return Vec::new();
    }

    let length = term.chars().count();
    let mut found = Vec::new();
    for column in &Column::ALL {
        let Some(value) = value(column) else {
            continue;
        };
        let text = column.text(value);
        found.extend(occurrences(&text, term).map(|position| Found {
            column: column.clone(),
            position,
            length,
        }));
    }

    // The fields the event happens to carry, which are columns only once they
    // are asked for by name. Read straight off the event rather than through
    // a `Column` for each: building one would mean a `String` per field per
    // event, and only a field which is found in needs a name.
    if let Ok(fields) = fields {
        for (name, value) in fields {
            let text = field_value(value).text();
            found.extend(occurrences(&text, term).map(|position| Found {
                column: Column::Field(name.clone()),
                position,
                length,
            }));
        }
    }

    found
}

/// Where each of `term`'s occurrences starts in `text`, counted in
/// characters.
///
/// Not overlapping, which is what [`str::match_indices`] gives: `aa` is found
/// in `aaa` once, at the first character. Counted in characters because a
/// position in a cell is only useful measured the way the cell is drawn, and
/// `match_indices` counts bytes.
fn occurrences<'a>(text: &'a str, term: &'a str) -> impl Iterator<Item = usize> + 'a {
    let mut chars = 0;
    let mut read = 0;
    text.match_indices(term).map(move |(at, _)| {
        // Only the gap since the last match is counted again, so the whole
        // text is walked once however many matches are in it.
        chars += text[read..at].chars().count();
        let position = chars;
        chars += term.chars().count();
        read = at + term.len();
        position
    })
}

/// Whether a span passes a filter, read as the spans view reads one: its
/// path, its time and its fields, and the fields of the spans it is inside;
/// see [`Subject::Span`].
pub(super) fn span_matches(model: &Model, span: &Span, filter: &Filter) -> bool {
    passes(model, Subject::Span(span), filter)
}

/// What a filter is read against.
#[derive(Debug, Clone, Copy)]
enum Subject<'a> {
    /// An event in the table of the events view, which has only its own
    /// fields.
    Event(&'a Event),
    /// An event drawn inside its spans, as the spans view draws it: a field
    /// it does not carry is read from the nearest of them which does, so
    /// that `field(method)` keeps every event inside a span which carries
    /// it.
    Nested(&'a Event),
    /// A span of the spans view, which has a path, a time and fields --
    /// its own, or the nearest of the spans it is inside's, as a nested
    /// event reads them -- and nothing for any other column.
    Span(&'a Span),
}

/// A [`Predicate`] with its literals read once, as what they are compared
/// with, rather than again for every event it is asked about.
#[derive(Debug)]
pub(super) enum Filter<'p> {
    /// A column on its own asks whether the event has one: `span` is the
    /// events inside a span, and `!span` the events outside every span.
    Has(&'p Column, &'p Equivalences),
    /// A literal on its own, which is always there; or a comparison the
    /// parser never builds, which nothing passes.
    Const(bool),
    Not(Box<Filter<'p>>),
    And(Box<Filter<'p>>, Box<Filter<'p>>),
    Or(Box<Filter<'p>>, Box<Filter<'p>>),
    Compare(&'p Symbol, Operand<'p>, Operand<'p>),
    /// `out(..)`, as the events it picks out of the model. An event is known
    /// by its address, which is the same wherever in the model it is read
    /// from, for as long as the model is borrowed.
    Out(HashSet<*const Event>),
    /// `<<` or `>>` with a range, as the two ends of it.
    Within {
        value: Operand<'p>,
        start: Operand<'p>,
        end: Operand<'p>,
        inclusive: bool,
    },
}

/// One side of a comparison.
#[derive(Debug)]
pub(super) enum Operand<'p> {
    Column(&'p Column, &'p Equivalences),
    /// A literal: the value it compares as, and the text it reads as for
    /// `>>`, `>>>` and `>><`.
    Literal(ColumnValue<'p>, Cow<'p, str>),
    /// A range anywhere but the containing side of `>>` or `<<`, which reads
    /// as nothing.
    Range,
}

impl<'p> Filter<'p> {
    /// `equivalences` say which fields a field column also reads, and `model`
    /// is what `out(..)` picks its events from.
    pub(super) fn new(
        predicate: &'p Predicate,
        model: &Model,
        equivalences: &'p Equivalences,
    ) -> Filter<'p> {
        let new = |p| Box::new(Filter::new(p, model, equivalences));
        match predicate {
            Predicate::Out(out) => Filter::Out(match outliers(model, out, equivalences) {
                Outliers::Found(events, _) => events,
                _ => HashSet::new(),
            }),
            Predicate::Atom(Atom::Column(column)) => Filter::Has(column, equivalences),
            Predicate::Atom(_) => Filter::Const(true),
            Predicate::Not(p) => Filter::Not(new(p)),
            Predicate::Binary(lhs, Symbol::And, rhs) => Filter::And(new(lhs), new(rhs)),
            Predicate::Binary(lhs, Symbol::Or, rhs) => Filter::Or(new(lhs), new(rhs)),
            Predicate::Binary(lhs, op, rhs) => match (&**lhs, &**rhs) {
                (Predicate::Atom(lhs), Predicate::Atom(rhs)) => {
                    // The column a literal is compared with, which is what it
                    // is read as.
                    let column = [lhs, rhs].into_iter().find_map(|atom| match atom {
                        Atom::Column(column) => Some(column),
                        _ => None,
                    });
                    let operand = |atom, sought| Operand::new(atom, column, sought, equivalences);
                    // `a << b` is `b >> a`.
                    let (op, lhs, rhs) = match op {
                        Symbol::Within => (&Symbol::Contains, rhs, lhs),
                        _ => (op, lhs, rhs),
                    };
                    match (op, lhs) {
                        (Symbol::Contains, Atom::Range(range)) => Filter::Within {
                            value: operand(rhs, false),
                            start: operand(&range.start, false),
                            end: operand(&range.end, false),
                            inclusive: range.inclusive,
                        },
                        _ => Filter::Compare(
                            op,
                            operand(lhs, false),
                            operand(rhs, *op == Symbol::Contains),
                        ),
                    }
                }
                // The parser builds a comparison out of two atoms and
                // nothing else.
                _ => Filter::Const(false),
            },
        }
    }
}

impl<'p> Operand<'p> {
    /// `atom` as one side of a comparison, the other side being `column` if
    /// either is one. `sought` says whether it is the text `>>` looks for.
    ///
    /// A filter is typed as text, so text is read as whatever it is compared
    /// with: `level >= warn` and `time > 2026-08-24T07:04:38Z` are the useful
    /// shapes. Text which does not read as one is left as text, which
    /// compares with neither. Text compared with a span is read as a span
    /// path; anywhere else `|>` is only two characters. In a span's path, a
    /// level with a `|>` after it is a whole id, but in sought text the last
    /// may be the start of one: `span >> 'request |> q'`.
    fn new(
        atom: &'p Atom,
        column: Option<&Column>,
        sought: bool,
        equivalences: &'p Equivalences,
    ) -> Operand<'p> {
        let text = |s: &'p String| ColumnValue::String(Cow::Borrowed(s));
        match atom {
            Atom::Column(column) => Operand::Column(column, equivalences),
            Atom::Number(number) => {
                Operand::Literal(ColumnValue::Number(*number), Cow::Owned(number.to_string()))
            }
            Atom::String(s) => match column {
                Some(Column::Span) => {
                    let path = span_path(s);
                    let read = match sought {
                        true => span_path_prefix(s),
                        false => path.clone(),
                    };
                    Operand::Literal(ColumnValue::String(Cow::Owned(path)), Cow::Owned(read))
                }
                Some(Column::Level) => Operand::Literal(
                    s.parse().map_or_else(|_| text(s), ColumnValue::Level),
                    Cow::Borrowed(s),
                ),
                Some(Column::Date | Column::Time) => Operand::Literal(
                    parse_timestamp(s).map_or_else(|| text(s), ColumnValue::Timestamp),
                    Cow::Borrowed(s),
                ),
                _ => Operand::Literal(text(s), Cow::Borrowed(s)),
            },
            // Compared by `>>` and `<<` alone, which read it without coming
            // here.
            Atom::Range(_) => Operand::Range,
        }
    }

    /// What the operand is worth for a subject: what the column holds, or
    /// what the literal says.
    fn value<'a>(&'a self, model: &'a Model, subject: Subject<'a>) -> Option<ColumnValue<'a>> {
        match self {
            Operand::Column(column, eqs) => compared_value(model, column, eqs, subject),
            Operand::Literal(value, _) => Some(value.reborrow()),
            Operand::Range => None,
        }
    }

    /// The text the operand reads as, for `>>`, `>>>` and `>><`. A column
    /// reads as the text it is drawn with, which is not the text it compares
    /// as: `time` is one instant and `09:00:00.000000` is how it looks. A span
    /// is the exception, and reads as its path; see [`compared_value`].
    fn text<'a>(&'a self, model: &'a Model, subject: Subject<'a>) -> Option<Cow<'a, str>> {
        match self {
            Operand::Column(column, eqs) => {
                compared_value(model, column, eqs, subject).map(|v| column.text(v))
            }
            Operand::Literal(_, text) => Some(Cow::Borrowed(text)),
            Operand::Range => None,
        }
    }
}

/// Whether an event, or a span, passes a filter.
///
/// A test which cannot be answered is failed rather than errored: an event
/// with nothing in a column fails every comparison on that column, `!=`
/// included, and so does a comparison between two kinds of value which do
/// not compare -- `level > 3`. `!` is how to ask for the events a test
/// leaves out, since it turns those failures into passes.
fn passes(model: &Model, subject: Subject, filter: &Filter) -> bool {
    match filter {
        Filter::Has(column, eqs) => compared_value(model, column, eqs, subject).is_some(),
        Filter::Const(passes) => *passes,
        Filter::Not(filter) => !passes(model, subject, filter),
        Filter::And(lhs, rhs) => passes(model, subject, lhs) && passes(model, subject, rhs),
        Filter::Or(lhs, rhs) => passes(model, subject, lhs) || passes(model, subject, rhs),
        Filter::Compare(op, lhs, rhs) => compare(model, subject, op, lhs, rhs),
        // A span is no row of any column's values.
        Filter::Out(events) => match subject {
            Subject::Event(event) | Subject::Nested(event) => {
                events.contains(&ptr::from_ref(event))
            }
            Subject::Span(_) => false,
        },
        // Between the two ends as the ends compare with it, so each is read
        // as whatever the left side is -- `level << info..warn` is a range of
        // levels -- and an end which does not compare with it answers
        // nothing, as `level > 3` does.
        Filter::Within {
            value,
            start,
            end,
            inclusive,
        } => {
            let Some(value) = value.value(model, subject) else {
                return false;
            };
            let bound = |end: &Operand| value.compare(&end.value(model, subject)?);
            match (bound(start), bound(end)) {
                (Some(start), Some(end)) => {
                    start.is_ge()
                        && match inclusive {
                            true => end.is_le(),
                            false => end.is_lt(),
                        }
                }
                _ => false,
            }
        }
    }
}

/// Whether a subject passes `lhs op rhs`.
fn compare(model: &Model, subject: Subject, op: &Symbol, lhs: &Operand, rhs: &Operand) -> bool {
    let texts = || Some((lhs.text(model, subject)?, rhs.text(model, subject)?));
    match op {
        // `>>` reads the text a column is shown as, so what is on the screen
        // is what is searched: `time >> 09:00` finds the events of an hour.
        Symbol::Contains => texts().is_some_and(|(text, sought)| text.contains(&*sought)),
        // Read as `>>` reads, the text on the screen -- except a span's path,
        // which is read a level at a time: `span >>> 'a |> b'` is `b` and
        // everything inside it, and not `a |> bc` beside it, which is what
        // the spans view's window takes it to be.
        Symbol::StartsWith => texts().is_some_and(|(text, sought)| match lhs {
            Operand::Column(Column::Span, _) => {
                text == sought || is_inside(&text, &sought, SPAN_SEPARATOR)
            }
            _ => text.starts_with(&*sought),
        }),
        Symbol::EndsWith => texts().is_some_and(|(text, sought)| text.ends_with(&*sought)),
        symbol => {
            let ordering = match (lhs.value(model, subject), rhs.value(model, subject)) {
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
    }
}

/// What a column is worth in a comparison: what is drawn for it, except for
/// a span, which is its whole path of ids.
///
/// The table draws a span's own name, and a name alone cannot say which of
/// two spans called `query` is meant, or ask for a span and every one inside
/// it -- which the path can, with `span >>> "outer"`. `span >>< "query.1"`
/// still finds a span by its id, which starts as its name does.
///
/// A span or a nested event reads a field it does not carry from the spans
/// it is inside; see [`Subject`].
fn compared_value<'a>(
    model: &'a Model,
    column: &Column,
    equivalences: &Equivalences,
    subject: Subject<'a>,
) -> Option<ColumnValue<'a>> {
    match (subject, column) {
        (Subject::Span(span), Column::Span) => Some(ColumnValue::String(Cow::Borrowed(&span.path))),
        (Subject::Span(span), Column::Field(name)) => {
            inherited(model, Some(span), name, equivalences)
        }
        (Subject::Span(span), column) => column.span_value(span, equivalences),
        (Subject::Event(event) | Subject::Nested(event), Column::Span) => event
            .span
            .map(|s| ColumnValue::String(Cow::Borrowed(&model.span(s).path))),
        // An equivalent field of the event's own is nearer than the strict
        // name in a span it is inside.
        (Subject::Nested(event), Column::Field(name)) => {
            match equivalences.field(&event.fields, name) {
                Some(value) => Some(field_value(value)),
                None => inherited(model, event.span.map(|s| model.span(s)), name, equivalences),
            }
        }
        (Subject::Event(event) | Subject::Nested(event), column) => {
            column.value(event, model, equivalences)
        }
    }
}

/// The field `name` of `span`, or of the nearest span it is inside which
/// carries it.
fn inherited<'a>(
    model: &'a Model,
    mut span: Option<&'a Span>,
    name: &str,
    equivalences: &Equivalences,
) -> Option<ColumnValue<'a>> {
    while let Some(s) = span {
        if let Some(value) = equivalences.field(&s.fields, name) {
            return Some(field_value(value));
        }
        span = s.parent().map(|p| model.span(p));
    }
    None
}

/// Text written as a span path, in the form a span's path is kept in:
/// `outer|>inner` is `outer.0 |> inner.0`, however much space was typed around
/// the `|>`, and a level with no number is the first span of its prefix.
///
/// A span's id has a number however few others share its prefix, but it is
/// drawn without one where none do, and that is what gets typed. A name
/// which ends in a number of its own, `v1.2`, has to be typed with its id's:
/// `v1.2.0`.
pub(crate) fn span_path(text: &str) -> String {
    span_levels(text)
        .map(|level| match level.rsplit_once('.') {
            Some((_, n)) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) => {
                level.to_owned()
            }
            // Nothing before a `|>` is not an id; `span >> '|> q'` asks for
            // a level inside another.
            _ if level.is_empty() => String::new(),
            _ => format!("{level}.0"),
        })
        .collect::<Vec<_>>()
        .join(SPAN_SEPARATOR)
}

/// Text written as the start of a span path, in the form a span's path is
/// kept in: the levels before the last are whole ids, read as [`span_path`]
/// reads them, and the last may be the start of one.
pub(crate) fn span_path_prefix(text: &str) -> String {
    match text.rsplit_once("|>") {
        Some((above, last)) => {
            format!("{}{SPAN_SEPARATOR}{}", span_path(above.trim()), last.trim())
        }
        None => text.to_owned(),
    }
}

/// The levels of text written as a span path, without the space around them.
fn span_levels(text: &str) -> impl Iterator<Item = &str> {
    let mut levels = text.split("|>");
    // A path with one level is not trimmed: ` a` is not `a`.
    let one = !text.contains("|>");
    std::iter::from_fn(move || {
        let level = levels.next()?;
        Some(if one { level } else { level.trim() })
    })
}

/// The events `out(..)` picks out of a model, or why it picks none.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Outliers {
    /// The outliers, by address -- see [`Filter::Out`] -- and how many events
    /// had a value in the column to be picked from.
    Found(HashSet<*const Event>, usize),
    NoneFound,
    /// More than half of the events, and how many were picked from: a column
    /// with no usual value, rather than one with unusual events.
    TooMany(usize, usize),
}

/// What the status bar says of an `out(..)`.
impl fmt::Display for Outliers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outliers::Found(events, total) => write!(f, "{} of {total}", events.len()),
            Outliers::NoneFound => f.write_str("no outliers found"),
            Outliers::TooMany(count, total) => {
                write!(f, "too many outliers ({count} of {total})")
            }
        }
    }
}

/// The events of `model` which `out` picks out, from every event with a value
/// in its column, whatever else the state leaves out.
///
/// A column whose every value is a number or a time is read as numbers, and
/// any other as text; see [`by_deviation`] and [`by_frequency`].
pub(crate) fn outliers(model: &Model, out: &Out, equivalences: &Equivalences) -> Outliers {
    let (events, values): (Vec<&Event>, Vec<ColumnValue>) = model
        .events()
        .iter()
        .filter_map(|e| Some((e, out.column.value(e, model, equivalences)?)))
        .unzip();
    let total = events.len();
    let numbers: Option<Vec<f64>> = values.iter().map(ColumnValue::as_number).collect();
    let picked = match numbers {
        Some(numbers) => by_deviation(&numbers, out.n.unwrap_or(2.0)),
        None => {
            let texts: Vec<_> = values.into_iter().map(|v| out.column.text(v)).collect();
            by_frequency(&texts, out.n.unwrap_or(80.0))
        }
    };

    let outliers: HashSet<_> = events
        .into_iter()
        .zip(picked)
        .filter(|(_, picked)| *picked)
        .map(|(e, _)| ptr::from_ref(e))
        .collect();
    match outliers.len() {
        0 => Outliers::NoneFound,
        count if count * 2 > total => Outliers::TooMany(count, total),
        _ => Outliers::Found(outliers, total),
    }
}

/// Whether each value is more than `n` standard deviations from the mean.
fn by_deviation(values: &[f64], n: f64) -> Vec<bool> {
    // Measured from the first value: a time is around 1e15 microseconds, and
    // summing a thousand of those would lose the microseconds between them.
    let origin = values.first().copied().unwrap_or_default();
    let count = values.len() as f64;
    let mean = values.iter().map(|v| v - origin).sum::<f64>() / count;
    let deviation = (values
        .iter()
        .map(|v| (v - origin - mean).powi(2))
        .sum::<f64>()
        / count)
        .sqrt();
    values
        .iter()
        .map(|v| (v - origin - mean).abs() > n * deviation)
        .collect()
}

/// Whether each text is uncommon: not among the most common texts which,
/// together, are at least `percent` of them.
///
/// If that takes more than half of the distinct texts, there is nothing usual
/// to stand out from, so their first 16 characters are tried instead, then
/// their first 8 -- which is where a message with an id in it has its common
/// part -- and then nothing is picked.
fn by_frequency(texts: &[Cow<str>], percent: f64) -> Vec<bool> {
    let wanted = percent / 100.0 * texts.len() as f64;
    for length in [None, Some(16), Some(8)] {
        let keys: Vec<&str> = texts
            .iter()
            .map(|t| match length.and_then(|n| t.char_indices().nth(n)) {
                Some((end, _)) => &t[..end],
                None => t,
            })
            .collect();
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for key in &keys {
            *counts.entry(key).or_default() += 1;
        }
        let mut counts: Vec<_> = counts.into_iter().collect();
        // By text after count, so that a tie picks the same way every time.
        counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        let mut covered = 0;
        let common: HashSet<&str> = counts
            .iter()
            .map_while(|&(key, count)| {
                ((covered as f64) < wanted).then(|| {
                    covered += count;
                    key
                })
            })
            .collect();
        if common.len() * 2 <= counts.len() {
            return keys.iter().map(|k| !common.contains(k)).collect();
        }
    }
    vec![false; texts.len()]
}

/// A column value as one side of a comparison in a filter, where it is also
/// what a literal says.
impl ColumnValue<'_> {
    /// How two values compare, or `None` when they do not compare at all.
    ///
    /// A string is read as a level or a time where it is compared with one,
    /// so that a level compares with a field which names one. A number and a
    /// string are left apart, so that quoting a number means something.
    fn compare(&self, other: &ColumnValue) -> Option<Ordering> {
        match (self, other) {
            (ColumnValue::Timestamp(lhs), ColumnValue::Timestamp(rhs)) => lhs.partial_cmp(rhs),
            (ColumnValue::String(lhs), ColumnValue::String(rhs)) => lhs.partial_cmp(rhs),
            (ColumnValue::Level(lhs), ColumnValue::Level(rhs)) => lhs.partial_cmp(rhs),
            (ColumnValue::Number(lhs), ColumnValue::Number(rhs)) => lhs.partial_cmp(rhs),
            (ColumnValue::Level(level), ColumnValue::String(text)) => {
                level.partial_cmp(&text.parse::<Level>().ok()?)
            }
            (ColumnValue::Timestamp(timestamp), ColumnValue::String(text)) => {
                timestamp.partial_cmp(&parse_timestamp(text)?)
            }
            // `thread` is whichever half of the thread it is asked about: a
            // number is compared with the id and text with the name, so
            // `thread == 2` and `thread == main` both mean what they look
            // like. A thread missing the half being asked about compares with
            // nothing, and so fails the test the way an empty column does --
            // `thread == 2` is not true of the thread named `2`.
            (ColumnValue::Thread(thread), ColumnValue::Number(number)) => {
                Number::from(thread.id?).partial_cmp(number)
            }
            (ColumnValue::Thread(thread), ColumnValue::String(text)) => {
                Some(Ord::cmp(thread.name.as_deref()?, &**text))
            }
            // Two threads compare as the model orders them, by id and then by
            // name.
            (ColumnValue::Thread(lhs), ColumnValue::Thread(rhs)) => lhs.partial_cmp(rhs),
            // The same comparisons with the text or the number typed on the
            // left, which read the other way round.
            (
                ColumnValue::String(_) | ColumnValue::Number(_),
                ColumnValue::Level(_) | ColumnValue::Timestamp(_) | ColumnValue::Thread(_),
            ) => other.compare(self).map(Ordering::reverse),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{args::parse_args, predicate::Predicate},
        data::display::{Cache, DataKind},
        session::{Order, ViewMode},
    };

    // Four events which differ in level, target, span and whether they have a
    // timestamp at all, so a filter can pick any one of them out.
    const WARNING: &str = r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"WARN","fields":{"message":"slow query"},"target":"demo::db","span":{"name":"query"},"spans":[{"name":"query"}]}"#;
    const FAILURE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"ERROR","fields":{"message":"job failed"},"target":"demo::worker"}"#;
    const NOTE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"listening"},"target":"demo::server"}"#;
    const UNTIMED: &str = r#"{"level":"INFO","fields":{"message":"minimal"},"target":"demo"}"#;

    /// A state which shows the message alone, in time order, narrowed by
    /// `filter`, `search` and the columns a `sort` line required.
    fn narrowed(filter: Option<&str>, search: Option<&str>, required: &[Column]) -> State {
        State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: filter.map(|f| {
                let args = parse_args(f).expect("the filter parses");
                Predicate::parse(&args, &Model::new()).expect("the filter is a predicate")
            }),
            sort_filters: required.to_vec(),
            search: search.map(str::to_owned),
            search_context: 0,
            highlight: None,
            view: ViewMode::Events,
            histogram: false,
            squash: crate::session::Squash::default(),
            equivalences: Default::default(),
        }
    }

    /// The messages a [`narrowed`] state leaves, in the order they are drawn.
    fn messages(model: &Model, state: &State) -> Vec<String> {
        let DataKind::Table(table) = Cache::new().render(model, state).kind else {
            panic!("not a table: {state:?}");
        };
        table.rows.iter().map(|row| row[0].clone()).collect()
    }

    /// The messages a filter leaves.
    fn filtered(model: &Model, filter: &str) -> Vec<String> {
        messages(model, &narrowed(Some(filter), None, &[]))
    }

    /// The messages a search term leaves.
    fn searched(model: &Model, term: &str) -> Vec<String> {
        messages(model, &narrowed(None, Some(term), &[]))
    }

    /// The messages left by a state which requires `columns` and filters by
    /// `filter`.
    fn with_required(model: &Model, filter: Option<&str>, columns: &[Column]) -> Vec<String> {
        messages(model, &narrowed(filter, None, columns))
    }

    #[test]
    fn a_comparison_keeps_the_events_which_pass_it() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

        // A level compares by severity, not by the way its name spells: the
        // text is read as a level because it is being compared with one.
        assert_eq!(
            filtered(&model, "level >= warn"),
            ["slow query", "job failed"]
        );
        assert_eq!(filtered(&model, "level == error"), ["job failed"]);
        // And a string compares as a string.
        assert_eq!(
            filtered(&model, "target > 'demo::s'"),
            ["job failed", "listening"]
        );
    }

    #[test]
    fn a_column_on_its_own_asks_whether_the_event_has_one() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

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
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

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
    fn ending_with_text_asks_for_it_at_the_back_only() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

        assert_eq!(filtered(&model, "message >>< query"), ["slow query"]);
        assert!(filtered(&model, "message >>< slow").is_empty());
        assert_eq!(
            filtered(&model, "target >>< er"),
            ["job failed", "listening"]
        );
    }

    #[test]
    fn a_span_compares_as_its_path_from_the_outermost_span() {
        // Two spans named `query`, one inside `request` and one on its own,
        // and a message which holds a `|>` of its own.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"nested"},"spans":[{"name":"request"},{"name":"query"}]}"#,
            r#"{"level":"INFO","fields":{"message":"alone"},"spans":[{"name":"query"}]}"#,
            r#"{"level":"INFO","fields":{"message":"in request"},"span":{"name":"request"}}"#,
            r#"{"level":"INFO","fields":{"message":"a|>b"}}"#,
        ]);

        // A path is of ids, and the two `query`s are numbered in the order
        // they were seen.
        assert_eq!(
            filtered(&model, "span == 'request.0 |> query.0'"),
            ["nested"]
        );
        // An id alone is a span at the root, and not one inside another.
        assert_eq!(filtered(&model, "span == 'query.1'"), ["alone"]);
        assert!(filtered(&model, "span == 'query.0'").is_empty());
        // However the `|>` is spaced, on either side of the comparison.
        assert_eq!(filtered(&model, "span == 'request.0|>query.0'"), ["nested"]);
        assert_eq!(
            filtered(&model, "'request.0  |>query.0' == span"),
            ["nested"]
        );
        // A span and everything inside it, and a span by its id wherever it
        // is.
        assert_eq!(
            filtered(&model, "span >>> request.0"),
            ["nested", "in request"]
        );
        assert_eq!(filtered(&model, "span >>< 'query.1'"), ["alone"]);
        assert_eq!(filtered(&model, "span >> query"), ["nested", "alone"]);
        // A level at a time: `req` is no span, only the start of one's name.
        assert!(filtered(&model, "span >>> req").is_empty());
        assert_eq!(filtered(&model, "span >> '|> q'"), ["nested"]);
        // Anything not compared with a span keeps its `|>` as it was typed.
        assert_eq!(filtered(&model, "message == 'a|>b'"), ["a|>b"]);
        assert!(filtered(&model, "message == 'a |> b'").is_empty());
    }

    #[test]
    fn a_level_typed_without_a_number_is_the_first_span_of_its_id() {
        // The side bar draws an id no other span shares without its `.0`, so
        // that is what gets typed -- and what a filter written before a
        // second span of the prefix arrived still says.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"nested"},"spans":[{"name":"request"},{"name":"query"}]}"#,
            r#"{"level":"INFO","fields":{"message":"alone"},"spans":[{"name":"query"}]}"#,
            r#"{"level":"INFO","fields":{"message":"v"},"spans":[{"name":"v1.2"}]}"#,
        ]);
        assert_eq!(filtered(&model, "span == 'request |> query'"), ["nested"]);
        assert_eq!(filtered(&model, "span >>> request"), ["nested"]);
        assert_eq!(filtered(&model, "span >>< query"), ["nested"]);
        assert_eq!(filtered(&model, "span >>< 'query.1'"), ["alone"]);
        assert!(filtered(&model, "span == query").is_empty());
        // `>>` reads the last level as the start of an id, and the levels
        // before it as whole ones.
        assert_eq!(filtered(&model, "span >> 'request |> q'"), ["nested"]);
        assert_eq!(filtered(&model, "span >> 'request'"), ["nested"]);
        // A name ending in what reads as a number is typed with its id's.
        assert!(filtered(&model, "span == 'v1.2'").is_empty());
        assert_eq!(filtered(&model, "span == 'v1.2.0'"), ["v"]);
    }

    #[test]
    fn starting_with_text_asks_for_it_at_the_front_only() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

        assert_eq!(filtered(&model, "message >> query"), ["slow query"]);
        assert!(filtered(&model, "message >>> query").is_empty());
        assert_eq!(filtered(&model, "message >>> slow"), ["slow query"]);
        // A prefix need not end at a `::`, and the whole text is a prefix of
        // itself.
        assert_eq!(filtered(&model, "target >>> 'demo::serv'"), ["listening"]);
        assert_eq!(filtered(&model, "target >>> demo").len(), 4);
        // Read as it is drawn, like `>>`.
        assert_eq!(
            filtered(&model, "time >>> '07:04:38.000002'"),
            ["job failed"]
        );
    }

    #[test]
    fn a_test_which_cannot_be_answered_is_failed() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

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
    fn whole_numbers_too_big_for_a_float_are_told_apart() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"two","id":9007199254740992}}"#,
            r#"{"level":"INFO","fields":{"message":"three","id":9007199254740993}}"#,
        ]);
        assert_eq!(filtered(&model, "field(id) == 9007199254740993"), ["three"]);
        assert_eq!(filtered(&model, "field(id) < 9007199254740993"), ["two"]);
        assert_eq!(filtered(&model, "field(id) >> 9007199254740993"), ["three"]);
    }

    #[test]
    fn a_timestamp_compares_with_the_text_of_one() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

        // A timestamp holds `-` and `:`, so it has to be quoted to be one
        // atom -- and then it is a string, read as a timestamp because it is
        // being compared with one.
        assert_eq!(
            filtered(&model, "time > '2026-08-24T07:04:38.000002Z'"),
            ["listening"]
        );
    }

    #[test]
    fn and_or_and_not_join_the_tests_they_are_written_between() {
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);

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
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        let args = parse_args("target >> 'demo::'").unwrap();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Level, Order::Descending)],
            filter: Some(Predicate::parse(&args, &Model::new()).unwrap()),
            sort_filters: Vec::new(),
            search: None,
            search_context: 0,
            highlight: None,
            view: ViewMode::Events,
            histogram: false,
            squash: crate::session::Squash::default(),
            equivalences: Default::default(),
        };
        let data = Cache::new().render(&model, &state);
        let DataKind::Table(table) = data.kind else {
            panic!("not a table");
        };

        assert_eq!(data.headers, ["message"]);
        assert_eq!(
            table.rows,
            [["job failed"], ["slow query"], ["listening"]]
                .map(|row| row.map(str::to_owned).to_vec())
        );
    }

    // Two more events, differing in file, line and thread, for the columns
    // the four above carry none of.
    const AT_LINE_9: &str = r#"{"timestamp":"2026-08-24T07:04:38.000004Z","level":"INFO","fields":{"message":"early line"},"filename":"src/main.rs","line_number":9,"threadName":"worker","threadId":"ThreadId(2)"}"#;
    const AT_LINE_100: &str = r#"{"timestamp":"2026-08-24T07:04:38.000005Z","level":"INFO","fields":{"message":"late line"},"filename":"src/lib.rs","line_number":100,"threadName":"main","threadId":"ThreadId(1)"}"#;

    #[test]
    fn the_source_and_thread_columns_can_be_filtered_on() {
        let model = Model::from_lines([WARNING, AT_LINE_9, AT_LINE_100]);

        // A line and a thread id compare as numbers, so a bare number on the
        // other side means what it says -- as text, `9 > 50` would be true.
        assert_eq!(filtered(&model, "line > 50"), ["late line"]);
        assert_eq!(filtered(&model, "thread_id == 2"), ["early line"]);
        // A filename holds `/`, which has to be quoted to be one argument.
        assert_eq!(filtered(&model, "filename >> 'main'"), ["early line"]);
        assert_eq!(filtered(&model, "thread_name == main"), ["late line"]);
        // The event without any of them fails every test on them, and is the
        // only one `!` keeps.
        assert_eq!(filtered(&model, "!line"), ["slow query"]);
    }

    // Two events carrying fields of their own, for the column which is named
    // by what is in it rather than by what it is.
    const COUNTED_3: &str = r#"{"timestamp":"2026-08-24T07:04:38.000009Z","level":"INFO","fields":{"message":"three","count":3,"route":"/api"}}"#;
    const COUNTED_10: &str = r#"{"timestamp":"2026-08-24T07:04:38.000010Z","level":"INFO","fields":{"message":"ten","count":10,"route":"/health"}}"#;

    #[test]
    fn a_field_column_is_filtered_the_way_any_other_is() {
        let model = Model::from_lines([WARNING, COUNTED_3, COUNTED_10]);

        // A numeric field compares as a number, so `> 5` means what it says.
        assert_eq!(filtered(&model, "field(count) > 5"), ["ten"]);
        assert_eq!(filtered(&model, "field(count) == 3"), ["three"]);
        // Any prefix of the word names the same column.
        assert_eq!(filtered(&model, "f(count) == 3"), ["three"]);
        // A string field compares as a string.
        assert_eq!(filtered(&model, "field(route) >> health"), ["ten"]);
        // On its own it asks whether the event carries the field at all, so
        // the event with no fields of its own is the one `!` keeps.
        assert_eq!(filtered(&model, "field(count)"), ["three", "ten"]);
        assert_eq!(filtered(&model, "!field(count)"), ["slow query"]);
        // And a field nothing carries is a column nothing has.
        assert!(filtered(&model, "field(nonesuch)").is_empty());
    }

    #[test]
    fn a_field_column_is_filtered_by_an_equivalent_field_too() {
        let model = Model::from_lines([COUNTED_3, COUNTED_10]);
        let mut state = narrowed(Some("field(n) > 5"), None, &[]);
        state
            .equivalences
            .add_pair("n".to_owned(), "count".to_owned())
            .unwrap();
        assert_eq!(messages(&model, &state), ["ten"]);
    }

    #[test]
    fn within_keeps_the_events_whose_value_is_in_the_range() {
        let model = Model::from_lines([WARNING, AT_LINE_9, AT_LINE_100, COUNTED_3, COUNTED_10]);

        // The end is left out unless the range says otherwise, and the start
        // is always in.
        assert_eq!(filtered(&model, "line << 9..100"), ["early line"]);
        assert_eq!(
            filtered(&model, "line << 9..=100"),
            ["early line", "late line"]
        );
        assert_eq!(filtered(&model, "field(count) << 3..10"), ["three"]);
        // A thread by its id, as `thread == 2` reads it.
        assert_eq!(filtered(&model, "thread << 2..3"), ["early line"]);
        // A field holding text is in no range of numbers, and neither is a
        // column the event has nothing in -- which `!` is how to ask for.
        assert!(filtered(&model, "field(route) << 0..1000").is_empty());
        assert_eq!(
            filtered(&model, "!(line << 0..1000)"),
            ["slow query", "three", "ten"]
        );
    }

    #[test]
    fn within_is_contains_with_its_sides_swapped() {
        let model = Model::from_lines([WARNING, FAILURE, AT_LINE_9, AT_LINE_100]);
        let same = |model, within, contains, expected: &[&str]| {
            assert_eq!(filtered(model, within), expected, "{within}");
            assert_eq!(filtered(model, contains), expected, "{contains}");
        };
        same(&model, "line << 9..100", "9..100 >> line", &["early line"]);
        same(
            &model,
            "level << warn..=error",
            "warn..=error >> level",
            &["slow query", "job failed"],
        );
        same(
            &model,
            "message << 'a slow query, a job failed'",
            "'a slow query, a job failed' >> message",
            &["slow query", "job failed"],
        );
        same(
            &model,
            "slow << message",
            "message >> slow",
            &["slow query"],
        );
        // Both as the text they are drawn with.
        same(
            &model,
            "line << 1009",
            "1009 >> line",
            &["early line", "late line"],
        );

        // A path which is looked in is one of whole ids; only one which is
        // looked for may end in the start of one.
        let nested = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"nested"},"spans":[{"name":"request"},{"name":"query"}]}"#,
        ]);
        same(
            &nested,
            "span << 'request |> query'",
            "'request |> query' >> span",
            &["nested"],
        );
        same(
            &nested,
            "'request |> q' << span",
            "span >> 'request |> q'",
            &["nested"],
        );
    }

    #[test]
    fn the_ends_of_a_range_are_read_as_whatever_they_are_compared_with() {
        // Which is what makes `<<` useful beyond numbers: each end is compared
        // with the value the way `>=` and `<` would compare it.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(
            filtered(&model, "level << info..error"),
            ["minimal", "slow query", "listening"]
        );
        assert_eq!(
            filtered(&model, "level << warn..=error"),
            ["slow query", "job failed"]
        );
        assert_eq!(
            filtered(
                &model,
                "time << '2026-08-24T07:04:38.000002Z'..='2026-08-24T07:04:38.000003Z'"
            ),
            ["job failed", "listening"]
        );
        assert_eq!(
            filtered(&model, "target << 'demo::s'..'demo::t'"),
            ["listening"]
        );
        // An end which does not compare with the value answers nothing, as
        // `level > 3` does, even when the other end would.
        assert!(filtered(&model, "level << 1..error").is_empty());
        // One which ends before it starts holds nothing, as in Rust, rather
        // than being read backwards; and one which ends where it starts holds
        // its one value only if it takes its end in.
        assert!(filtered(&model, "level << error..info").is_empty());
        assert!(filtered(&model, "level << warn..warn").is_empty());
        assert_eq!(filtered(&model, "level << warn..=warn"), ["slow query"]);
    }

    #[test]
    fn an_escape_in_a_quoted_string_is_the_character_it_stands_for() {
        // What the escapes are for: a newline cannot be typed into the
        // prompt, so it has to be written.
        const TWO_LINES: &str = r#"{"timestamp":"2026-08-24T07:04:38.000011Z","level":"INFO","fields":{"message":"first\nsecond"}}"#;
        const APOSTROPHE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000012Z","level":"INFO","fields":{"message":"it's here"}}"#;
        let model = Model::from_lines([WARNING, TWO_LINES, APOSTROPHE]);

        assert_eq!(filtered(&model, r"message >> '\n'"), ["first\nsecond"]);
        assert_eq!(
            filtered(&model, r"message == 'first\nsecond'"),
            ["first\nsecond"]
        );
        // An escaped quote is text rather than the end of the string.
        assert_eq!(filtered(&model, r"message >> 'it\'s'"), ["it's here"]);
        // And the same text without the escape, in the other quotes.
        assert_eq!(filtered(&model, r#"message >> "it's""#), ["it's here"]);
        // The two characters `\` and `n` are what an escaped backslash gives,
        // which is not the newline the escape without it does.
        assert!(filtered(&model, r"message >> '\\n'").is_empty());
    }

    #[test]
    fn a_call_which_names_no_column_is_an_error_and_not_a_string() {
        // An unknown word is read as a string, since that is what makes
        // `message >> timeout` writable without quotes. Parentheses are not
        // typed by mistake, so a call which names no column is reported.
        let args = parse_args("nonesuch(count)").expect("the arguments parse");
        let Err(error) = Predicate::parse(&args, &Model::new()) else {
            panic!("`nonesuch(count)` names no column");
        };
        assert_eq!(error.message(), "no column named `nonesuch(count)`");
    }

    /// An event with a message and, if there is one, a `count` field.
    fn logged(message: &str, count: Option<&str>) -> String {
        let count = count.map_or(String::new(), |c| format!(r#","count":{c}"#));
        format!(r#"{{"level":"INFO","fields":{{"message":"{message}"{count}}}}}"#)
    }

    /// The model of events with these messages and no count.
    fn said(messages: &[&str]) -> Model {
        Model::from_lines(messages.iter().map(|m| logged(m, None)))
    }

    /// What the status bar says of `out(..)`, written as it is typed.
    fn explained(model: &Model, out: &str) -> String {
        let args = parse_args(out).unwrap();
        let Predicate::Out(out) = Predicate::parse(&args, &Model::new()).unwrap() else {
            panic!("`{out}` is no `out(..)`");
        };
        outliers(model, &out, &Equivalences::default()).to_string()
    }

    #[test]
    fn a_number_is_an_outlier_more_than_n_deviations_from_the_mean() {
        // Nine 10s and a 100: a mean of 19 and a deviation of 27, so the 100
        // is three deviations out and the 10s a third of one. The event with
        // no count is neither picked nor counted.
        let mut lines: Vec<_> = (0..9)
            .map(|i| logged(&format!("m{i}"), Some("10")))
            .collect();
        lines.push(logged("big", Some("100")));
        lines.push(logged("none", None));
        let model = Model::from_lines(lines);
        assert_eq!(filtered(&model, "out(field(count))"), ["big"]);
        assert_eq!(explained(&model, "out(field(count))"), "1 of 10");
        assert_eq!(
            explained(&model, "out(field(count), 4)"),
            "no outliers found"
        );
    }

    #[test]
    fn a_time_is_read_as_a_number() {
        let at = |s: u32, message: &str| {
            format!(
                r#"{{"timestamp":"2026-08-24T{:02}:{:02}:{:02}Z","level":"INFO","fields":{{"message":"{message}"}}}}"#,
                s / 3600,
                s / 60 % 60,
                s % 60
            )
        };
        let mut lines: Vec<_> = (0..9).map(|s| at(s, "early")).collect();
        lines.push(at(3600, "late"));
        let model = Model::from_lines(lines);
        assert_eq!(filtered(&model, "out(time)"), ["late"]);
    }

    #[test]
    fn a_text_is_an_outlier_outside_the_most_common_texts() {
        let model = said(&[
            "ok", "ok", "ok", "ok", "boom", "ok", "ok", "ok", "ok", "bang",
        ]);
        assert_eq!(filtered(&model, "out(message)"), ["boom", "bang"]);
        assert_eq!(explained(&model, "out(message)"), "2 of 10");
        // Every text is needed to cover all of them, which leaves none out.
        assert_eq!(explained(&model, "out(message, 100)"), "no outliers found");
    }

    #[test]
    fn texts_too_varied_to_have_common_ones_are_cut_to_their_start() {
        // Every message is different, as one with an id in it is, but the
        // first 16 characters of all but one of them are the same.
        let mut messages: Vec<_> = (0..9).map(|i| format!("request handled id={i}")).collect();
        messages.push("panic: something".to_owned());
        let model = said(&messages.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(filtered(&model, "out(message)"), ["panic: something"]);

        // And the first 8, when the id comes sooner.
        let mut messages: Vec<_> = (0..9).map(|i| format!("request {i} handled")).collect();
        messages.push("panic now".to_owned());
        let model = said(&messages.iter().map(String::as_str).collect::<Vec<_>>());
        assert_eq!(filtered(&model, "out(message)"), ["panic now"]);

        // With nothing in common even then, nothing is picked.
        let model = said(&["a", "b", "c", "d"]);
        assert_eq!(explained(&model, "out(message)"), "no outliers found");
        assert!(filtered(&model, "out(message)").is_empty());
    }

    #[test]
    fn more_than_half_of_the_events_are_too_many_to_be_outliers() {
        let model = said(&["a", "a", "a", "a", "b", "b", "b", "c", "c", "c"]);
        assert_eq!(
            explained(&model, "out(message, 30)"),
            "too many outliers (6 of 10)"
        );
        assert!(filtered(&model, "out(message, 30)").is_empty());
        assert_eq!(filtered(&model, "!out(message, 30)").len(), 10);
    }

    #[test]
    fn a_location_is_filtered_and_searched_as_its_text() {
        let model = Model::from_lines([WARNING, AT_LINE_9, AT_LINE_100]);

        // A location holds `/` and `:`, so it is quoted the way a filename is.
        assert_eq!(
            filtered(&model, "location == 'src/main.rs:9'"),
            ["early line"]
        );
        assert_eq!(filtered(&model, "location >> ':100'"), ["late line"]);
        // Every column is searched, so the file and line together find an
        // event which shows neither of them.
        assert_eq!(searched(&model, "src/main.rs:9"), ["early line"]);
        // The event with no file has no location, so `!` keeps it alone.
        assert_eq!(filtered(&model, "!location"), ["slow query"]);
    }

    #[test]
    fn thread_is_compared_by_id_against_a_number_and_by_name_against_text() {
        let model = Model::from_lines([WARNING, AT_LINE_9, AT_LINE_100]);

        // A number reads the id, and text reads the name, so the one column
        // answers both questions.
        assert_eq!(filtered(&model, "thread == 2"), ["early line"]);
        assert_eq!(filtered(&model, "thread == main"), ["late line"]);
        // And the orderings go the same way round whichever side the literal
        // was typed on.
        assert_eq!(filtered(&model, "thread > 1"), ["early line"]);
        assert_eq!(filtered(&model, "1 < thread"), ["early line"]);
        assert_eq!(filtered(&model, "thread < main2"), ["late line"]);
        assert_eq!(filtered(&model, "main2 > thread"), ["late line"]);
    }

    #[test]
    fn thread_is_there_when_either_half_of_it_is() {
        // A thread with a name and no id, and one with an id and no name:
        // `thread` is true of both, while the halves are each true of one.
        const NAMED_ONLY: &str = r#"{"timestamp":"2026-08-24T07:04:38.000006Z","level":"INFO","fields":{"message":"named"},"threadName":"solo"}"#;
        const ID_ONLY: &str = r#"{"timestamp":"2026-08-24T07:04:38.000007Z","level":"INFO","fields":{"message":"numbered"},"threadId":"ThreadId(7)"}"#;
        let model = Model::from_lines([WARNING, NAMED_ONLY, ID_ONLY]);

        assert_eq!(filtered(&model, "thread"), ["named", "numbered"]);
        assert_eq!(filtered(&model, "thread_name"), ["named"]);
        assert_eq!(filtered(&model, "thread_id"), ["numbered"]);
        // The event with no thread at all is the only one `!` keeps.
        assert_eq!(filtered(&model, "!thread"), ["slow query"]);

        // A comparison still needs the half it asks about, so the thread with
        // only a name fails a test on the id rather than falling back to it.
        assert_eq!(filtered(&model, "thread == 7"), ["numbered"]);
        assert_eq!(filtered(&model, "thread == solo"), ["named"]);
    }

    #[test]
    fn a_thread_named_as_a_number_is_not_that_id() {
        // The two halves are kept apart, so a number reads the id even when
        // the name would have matched it: quoting is how to ask for the name.
        const NAMED_SEVEN: &str = r#"{"timestamp":"2026-08-24T07:04:38.000008Z","level":"INFO","fields":{"message":"named seven"},"threadName":"7"}"#;
        let model = Model::from_lines([NAMED_SEVEN]);

        assert!(filtered(&model, "thread == 7").is_empty());
        assert_eq!(filtered(&model, "thread == '7'"), ["named seven"]);
    }

    /// An event carrying three fields of its own, two of them not strings.
    const WITH_FIELDS: &str = r#"{"timestamp":"2026-08-24T07:04:38.000013Z","level":"INFO","fields":{"message":"handled","route":"/api/users","count":3,"ratio":1.5},"target":"demo"}"#;

    /// Where a search term is found in one event, as `(column, position)`.
    fn found(line: &str, term: &str) -> Vec<(Column, usize)> {
        let model = Model::from_lines([line]);
        find_text(&model, &model.events()[0], term, &Equivalences::default())
            .into_iter()
            .map(|f| (f.column, f.position))
            .collect()
    }

    #[test]
    fn a_search_reads_the_fields_an_event_carries() {
        // The point of it: a field is not a column until it is asked for by
        // name, and a term has to find one whether or not it has been.
        let model = Model::from_lines([WARNING, WITH_FIELDS]);
        assert_eq!(searched(&model, "/api/users"), ["handled"]);
        // A number is read as the text its cell shows, the way every other
        // column is.
        assert_eq!(searched(&model, "1.5"), ["handled"]);
        // The name of a field is not its value, so it is not what is
        // searched -- `fields` is where the names are listed.
        assert!(searched(&model, "ratio").is_empty());
    }

    #[test]
    fn a_search_says_where_it_found_the_term() {
        // Where the term is drawn in bold in the table.
        assert_eq!(found(WITH_FIELDS, "demo"), [(Column::Target, 0)]);
        assert_eq!(
            found(WITH_FIELDS, "/api/users"),
            [(Column::Field("route".to_owned()), 0)]
        );
        assert_eq!(
            found(WITH_FIELDS, "1.5"),
            [(Column::Field("ratio".to_owned()), 0)]
        );
        assert!(found(WITH_FIELDS, "nonesuch").is_empty());

        // A column and a field holding the same text are both found in:
        // either of them may be the one on the screen.
        assert_eq!(
            found(WITH_FIELDS, "handled"),
            [
                (Column::Message, 0),
                (Column::Field("message".to_owned()), 0)
            ]
        );
    }

    #[test]
    fn a_search_finds_every_occurrence_and_not_only_the_first() {
        // Twice in one column, and in more than one column, all of them
        // drawn in bold.
        const REPEATED: &str =
            r#"{"level":"INFO","fields":{"message":"ab ab","tag":"ab"},"target":"ab"}"#;
        assert_eq!(
            found(REPEATED, "ab"),
            [
                (Column::Message, 0),
                (Column::Message, 3),
                (Column::Target, 0),
                (Column::Field("message".to_owned()), 0),
                (Column::Field("message".to_owned()), 3),
                (Column::Field("tag".to_owned()), 0),
            ]
        );

        // Overlapping occurrences are counted the way `match_indices` counts
        // them: `aa` is in `aaa` once, at the first character.
        const TRIPLE: &str = r#"{"level":"INFO","fields":{"message":"aaa"}}"#;
        assert_eq!(
            found(TRIPLE, "aa"),
            [
                (Column::Message, 0),
                (Column::Field("message".to_owned()), 0)
            ]
        );
        assert_eq!(
            found(TRIPLE, "a"),
            [
                (Column::Message, 0),
                (Column::Message, 1),
                (Column::Message, 2),
                (Column::Field("message".to_owned()), 0),
                (Column::Field("message".to_owned()), 1),
                (Column::Field("message".to_owned()), 2),
            ]
        );
    }

    #[test]
    fn a_position_is_counted_in_characters_and_not_in_bytes() {
        // A position in a cell is only useful measured the way the cell is
        // drawn, and `match_indices` counts bytes: `é` is two of those.
        const WIDE: &str = r#"{"level":"INFO","fields":{"message":"éé x éé x"}}"#;
        assert_eq!(
            found(WIDE, "x"),
            [
                (Column::Message, 3),
                (Column::Message, 8),
                (Column::Field("message".to_owned()), 3),
                (Column::Field("message".to_owned()), 8),
            ]
        );
    }

    #[test]
    fn a_search_for_nothing_keeps_every_event_and_locates_none_of_them() {
        // An empty term is in every event and nowhere in particular, so the
        // events are kept without asking where.
        let model = Model::from_lines([WARNING, WITH_FIELDS]);
        assert_eq!(searched(&model, ""), ["slow query", "handled"]);
        assert!(found(WITH_FIELDS, "").is_empty());
    }

    #[test]
    fn a_search_reads_the_source_and_thread_columns_too() {
        // Every column is searched, not only the displayed ones, so a term
        // finds an event by a file it is nowhere on the screen.
        let model = Model::from_lines([WARNING, AT_LINE_9, AT_LINE_100]);
        assert_eq!(searched(&model, "src/lib.rs"), ["late line"]);
        assert_eq!(searched(&model, "worker"), ["early line"]);
    }

    #[test]
    fn a_search_term_is_looked_for_in_every_column() {
        // One term, found in a different column each time: the message, the
        // span, the target, and the level -- which is drawn in lower case, so
        // that is how it is found.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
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
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(searched(&model, "::db"), ["slow query"]);
    }

    #[test]
    fn a_search_reads_a_column_as_it_is_drawn() {
        // A timestamp is one instant and the table shows two spellings of it,
        // so both are searchable -- and neither is the text the event was read
        // from.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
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
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert!(searched(&model, "Query").is_empty());
        assert!(searched(&model, "WARN").is_empty());
    }

    #[test]
    fn a_search_and_a_filter_both_have_to_pass() {
        // Either one alone keeps more than the two of them together do, so
        // this is the check that the search narrows the filtered table rather
        // than replacing what it left.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(
            filtered(&model, "level >= warn"),
            ["slow query", "job failed"]
        );
        assert_eq!(
            searched(&model, "demo"),
            ["minimal", "slow query", "job failed", "listening"]
        );
        assert_eq!(
            messages(&model, &narrowed(Some("level >= warn"), Some("demo"), &[])),
            ["slow query", "job failed"]
        );
    }

    #[test]
    fn a_field_too_big_for_an_i64_is_compared_as_a_number() {
        // Ids are often `u64`s picked at random, so half of them are this big.
        let model = Model::from_lines([
            r#"{"fields":{"message":"big","id":18446744073709551615}}"#,
            r#"{"fields":{"message":"next","id":18446744073709551614}}"#,
            r#"{"fields":{"message":"small","id":5}}"#,
        ]);
        let kept = |filter| with_required(&model, Some(filter), &[]);
        assert_eq!(kept("field(id) == 18446744073709551615"), ["big"]);
        assert_eq!(kept("field(id) > 5"), ["big", "next"]);
    }

    #[test]
    fn a_column_a_sort_line_required_leaves_out_the_events_without_it() {
        // Only one of the four is in a span, and only one is untimed, so
        // either requirement can be told apart from no requirement at all.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(with_required(&model, None, &[Column::Span]), ["slow query"]);
        assert_eq!(
            with_required(&model, None, &[Column::Time]),
            ["slow query", "job failed", "listening"]
        );
    }

    #[test]
    fn a_required_column_and_a_filter_both_have_to_pass() {
        // The two halves of the filter narrow the table together, the way
        // the one predicate `State::filter_predicate` writes them as would.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(
            with_required(&model, Some("level >= warn"), &[Column::Span]),
            ["slow query"]
        );
        // And the filter is not replaced by the requirement: `job failed` has
        // the level and not the span, `listening` the other way about --
        // neither passes both.
        assert_eq!(
            with_required(&model, Some("level >= error"), &[Column::Span]),
            [] as [String; 0]
        );
    }

    #[test]
    fn every_required_column_has_to_be_there() {
        // A second requirement can only take more away, never put back what
        // the first one left out.
        let model = Model::from_lines([WARNING, FAILURE, NOTE, UNTIMED]);
        assert_eq!(
            with_required(&model, None, &[Column::Span, Column::Time]),
            ["slow query"]
        );
        assert_eq!(
            with_required(&model, None, &[Column::Span, Column::Message]),
            ["slow query"]
        );
    }
}
