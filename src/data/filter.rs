use std::cmp::Ordering;

use jiff::Timestamp;

use crate::{
    cmd::{
        Column,
        args::Symbol,
        predicate::{Atom, Predicate},
    },
    data::{
        display::ColumnValue,
        json::Level,
        model::{Event, Model, parse_timestamp},
    },
    session::State,
};

/// Whether an event is drawn.
///
/// The filter, the columns a `sort` line required and the search term narrow
/// the table for reasons of their own, so an event has to pass all of them
/// rather than any one.
///
/// The filter and the required columns are read one after the other rather
/// than as the one predicate [`State::filter_predicate`] puts them into: this
/// runs for every event, and that builds a predicate to do it.
pub(super) fn shown(model: &Model, event: &Event, state: &State) -> bool {
    if let Some(predicate) = &state.filter
        && !matches(model, event, predicate)
    {
        return false;
    }

    // A required column is the atomic-column test written out: the event has
    // to have something there.
    if state
        .sort_filters
        .iter()
        .any(|c| c.value(event, model).is_none())
    {
        return false;
    }

    match &state.search {
        Some(term) => holds_text(model, event, term),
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
fn holds_text(model: &Model, event: &Event, term: &str) -> bool {
    Column::ALL.iter().any(|column| {
        column
            .value(event, model)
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
fn matches(model: &Model, event: &Event, predicate: &Predicate) -> bool {
    match predicate {
        // A column on its own asks whether the event has one: `span` is
        // the events inside a span, and `!span` the events outside every
        // span. A literal is always there, so it is always true.
        Predicate::Atom(atom) => match atom {
            Atom::Column(column) => column.value(event, model).is_some(),
            Atom::Number(_) | Atom::String(_) => true,
        },
        Predicate::Not(predicate) => !matches(model, event, predicate),
        Predicate::Binary(lhs, op, rhs) => match (op, &**lhs, &**rhs) {
            (Symbol::And, ..) => matches(model, event, lhs) && matches(model, event, rhs),
            (Symbol::Or, ..) => matches(model, event, lhs) || matches(model, event, rhs),
            // `>>` reads the text a column is shown as, so what is on
            // the screen is what is searched: `time >> 09:00` finds the
            // events of an hour.
            (Symbol::Contains, Predicate::Atom(lhs), Predicate::Atom(rhs)) => {
                match (atom_text(model, lhs, event), atom_text(model, rhs, event)) {
                    (Some(text), Some(sought)) => text.contains(&sought),
                    _ => false,
                }
            }
            (symbol, Predicate::Atom(lhs), Predicate::Atom(rhs)) => {
                let ordering = match (atom_value(model, lhs, event), atom_value(model, rhs, event))
                {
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
fn atom_value(model: &Model, atom: &Atom, event: &Event) -> Option<Operand> {
    match atom {
        Atom::Column(column) => column.value(event, model).map(Operand::from),
        Atom::Number(number) => Some(Operand::Number(*number)),
        Atom::String(string) => Some(Operand::String(string.clone())),
    }
}

/// The text an operand reads as, for `>>`. A column reads as the
/// text it is drawn with, which is not the text it compares as: `time` is
/// one instant and `09:00:00.000000` is how it looks.
fn atom_text(model: &Model, atom: &Atom, event: &Event) -> Option<String> {
    match atom {
        Atom::Column(column) => column.value(event, model).map(|v| column.stringify(v)),
        Atom::Number(number) => Some(number.to_string()),
        Atom::String(string) => Some(string.clone()),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{args::parse_args, predicate::Predicate},
        data::{
            display::{Cache, Data},
            json,
        },
        session::Order,
    };

    fn event(json: &str) -> json::Event {
        serde_json::from_str(json).unwrap()
    }

    fn model(lines: &[&str]) -> Model {
        lines.iter().map(|line| event(line)).collect()
    }

    // Four events which differ in level, target, span and whether they have a
    // timestamp at all, so a filter can pick any one of them out.
    const WARNING: &str = r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"WARN","fields":{"message":"slow query"},"target":"demo::db","span":{"name":"query"},"spans":[{"name":"query"}]}"#;
    const FAILURE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"ERROR","fields":{"message":"job failed"},"target":"demo::worker"}"#;
    const NOTE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":"listening"},"target":"demo::server"}"#;
    const UNTIMED: &str = r#"{"level":"INFO","fields":{"message":"minimal"},"target":"demo"}"#;

    /// The messages a filter leaves, in the order they are drawn.
    fn filtered(model: &Model, filter: &str) -> Vec<String> {
        let args = parse_args(filter).expect("the filter parses");
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: Some(Predicate::parse(&args).expect("the filter is a predicate")),
            sort_filters: Vec::new(),
            search: None,
        };
        let Data::Table(table) = Cache::new().render(model, &state) else {
            panic!("not a table: `{filter}`");
        };
        table
            .rows
            .clone()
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
        let args = parse_args("target >> 'demo::'").unwrap();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Level, Order::Descending)],
            filter: Some(Predicate::parse(&args).unwrap()),
            sort_filters: Vec::new(),
            search: None,
        };
        let Data::Table(table) = Cache::new().render(&model, &state) else {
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
            sort_filters: Vec::new(),
            search: Some(term.to_owned()),
        };
        let Data::Table(table) = Cache::new().render(model, &state) else {
            panic!("not a table: `{term}`");
        };
        table
            .rows
            .clone()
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
        let args = parse_args("level >= warn").unwrap();
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: Some(Predicate::parse(&args).unwrap()),
            sort_filters: Vec::new(),
            search: Some("demo".to_owned()),
        };
        let Data::Table(table) = Cache::new().render(&model, &state) else {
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

    /// The messages left by a state which requires `columns` and filters by
    /// `filter`, in the order they are drawn.
    fn with_required(model: &Model, filter: Option<&str>, columns: &[Column]) -> Vec<String> {
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Time, Order::Ascending)],
            filter: filter.map(|f| Predicate::parse(&parse_args(f).unwrap()).unwrap()),
            sort_filters: columns.to_vec(),
            search: None,
        };
        let Data::Table(table) = Cache::new().render(model, &state) else {
            panic!("not a table");
        };
        table
            .rows
            .clone()
            .into_iter()
            .map(|mut row| row.remove(0))
            .collect()
    }

    #[test]
    fn a_column_a_sort_line_required_leaves_out_the_events_without_it() {
        // Only one of the four is in a span, and only one is untimed, so
        // either requirement can be told apart from no requirement at all.
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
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
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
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
        let model = model(&[WARNING, FAILURE, NOTE, UNTIMED]);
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
