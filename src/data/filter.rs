use std::cmp::Ordering;

use jiff::Timestamp;

use crate::{
    cmd::{
        Column,
        args::Symbol,
        predicate::{Atom, Predicate},
    },
    data::{
        display::{ColumnValue, field_value},
        json::Level,
        model::{Event, Model, Thread, parse_timestamp},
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
        // A term of no text is in every event and nowhere in particular, so
        // there is nothing to find and nothing to leave out.
        Some(term) if term.is_empty() => true,
        Some(term) => !find_text(model, event, term).is_empty(),
        None => true,
    }
}

/// Where a search term was found in an event.
///
/// Nothing reads this yet -- [`shown`] asks only whether the list is empty --
/// so it is carried rather than used: where the term is, is what a mark drawn
/// under it in the table will be placed from, and here is where it is known.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code, reason = "kept for highlighting")]
pub(super) struct Found {
    /// The column whose text holds the term.
    pub column: Column,
    /// Where the term starts in that column's text, counted in characters
    /// rather than bytes so that it lines up with the cell as it is drawn.
    pub position: usize,
}

/// Every place `term` is found in an event, which is what `search` keeps an
/// event for.
///
/// Every one of them rather than the first: a term can be in more than one
/// column, and more than once in one of them, and every one of those is
/// somewhere a mark will have to go.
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
fn find_text(model: &Model, event: &Event, term: &str) -> Vec<Found> {
    // Every position in every text would be a match, which is no use to
    // anything; `shown` keeps the event without asking.
    if term.is_empty() {
        return Vec::new();
    }

    let mut found = Vec::new();
    for column in &Column::ALL {
        let Some(value) = column.value(event, model) else {
            continue;
        };
        let text = column.stringify(value);
        found.extend(occurrences(&text, term).map(|position| Found {
            column: column.clone(),
            position,
        }));
    }

    // The fields the event happens to carry, which are columns only once they
    // are asked for by name. Read straight off the event rather than through
    // a `Column` for each: building one would mean a `String` per field per
    // event, and only a field which is found in needs a name.
    if let Ok(fields) = &event.fields {
        for (name, value) in fields {
            let text = field_value(value).loose_text();
            found.extend(occurrences(&text, term).map(|position| Found {
                column: Column::Field(name.clone()),
                position,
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
    Thread(Thread),
}

impl From<ColumnValue> for Operand {
    fn from(value: ColumnValue) -> Operand {
        match value {
            ColumnValue::Timestamp(timestamp) => Operand::Timestamp(timestamp),
            ColumnValue::String(string) => Operand::String(string),
            ColumnValue::Level(level) => Operand::Level(level),
            ColumnValue::Number(number) => Operand::Number(number),
            ColumnValue::Thread(thread) => Operand::Thread(thread),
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
            // `thread` is whichever half of the thread it is asked about: a
            // number is compared with the id and text with the name, so
            // `thread == 2` and `thread == main` both mean what they look
            // like. A thread missing the half being asked about compares with
            // nothing, and so fails the test the way an empty column does --
            // `thread == 2` is not true of the thread named `2`.
            (Operand::Thread(thread), Operand::Number(number))
            | (Operand::Number(number), Operand::Thread(thread)) => {
                let id = thread.id? as f64;
                match self {
                    Operand::Thread(_) => id.partial_cmp(number),
                    _ => number.partial_cmp(&id),
                }
            }
            (Operand::Thread(thread), Operand::String(text))
            | (Operand::String(text), Operand::Thread(thread)) => {
                let name = thread.name.as_deref()?;
                match self {
                    Operand::Thread(_) => Some(Ord::cmp(name, text.as_str())),
                    _ => Some(Ord::cmp(text.as_str(), name)),
                }
            }
            // Two threads compare as the model orders them, by id and then by
            // name.
            (Operand::Thread(lhs), Operand::Thread(rhs)) => lhs.partial_cmp(rhs),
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

    // Two more events, differing in file, line and thread, for the columns
    // the four above carry none of.
    const AT_LINE_9: &str = r#"{"timestamp":"2026-08-24T07:04:38.000004Z","level":"INFO","fields":{"message":"early line"},"filename":"src/main.rs","line_number":9,"threadName":"worker","threadId":"ThreadId(2)"}"#;
    const AT_LINE_100: &str = r#"{"timestamp":"2026-08-24T07:04:38.000005Z","level":"INFO","fields":{"message":"late line"},"filename":"src/lib.rs","line_number":100,"threadName":"main","threadId":"ThreadId(1)"}"#;

    #[test]
    fn the_source_and_thread_columns_can_be_filtered_on() {
        let model = model(&[WARNING, AT_LINE_9, AT_LINE_100]);

        // A line and a thread id compare as numbers, so a bare number on the
        // other side means what it says -- as text, `9 > 50` would be true.
        assert_eq!(filtered(&model, "line > 50"), ["late line"]);
        assert_eq!(filtered(&model, "thread_id == 2"), ["early line"]);
        // A filename holds `/`, which has to be quoted like a target's `::`.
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
        let model = model(&[WARNING, COUNTED_3, COUNTED_10]);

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
    fn an_escape_in_a_quoted_string_is_the_character_it_stands_for() {
        // What the escapes are for: a newline cannot be typed into the
        // prompt, so it has to be written.
        const TWO_LINES: &str = r#"{"timestamp":"2026-08-24T07:04:38.000011Z","level":"INFO","fields":{"message":"first\nsecond"}}"#;
        const APOSTROPHE: &str = r#"{"timestamp":"2026-08-24T07:04:38.000012Z","level":"INFO","fields":{"message":"it's here"}}"#;
        let model = model(&[WARNING, TWO_LINES, APOSTROPHE]);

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
        let Err(error) = Predicate::parse(&args) else {
            panic!("`nonesuch(count)` names no column");
        };
        assert_eq!(error.message(), "no column named `nonesuch(count)`");
    }

    #[test]
    fn a_location_is_filtered_and_searched_as_its_text() {
        let model = model(&[WARNING, AT_LINE_9, AT_LINE_100]);

        // A location holds `/` and `:`, so it is quoted the way a target is.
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
        let model = model(&[WARNING, AT_LINE_9, AT_LINE_100]);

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
        let model = model(&[WARNING, NAMED_ONLY, ID_ONLY]);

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
        let model = model(&[NAMED_SEVEN]);

        assert!(filtered(&model, "thread == 7").is_empty());
        assert_eq!(filtered(&model, "thread == '7'"), ["named seven"]);
    }

    /// An event carrying three fields of its own, two of them not strings.
    const WITH_FIELDS: &str = r#"{"timestamp":"2026-08-24T07:04:38.000013Z","level":"INFO","fields":{"message":"handled","route":"/api/users","count":3,"ratio":1.5},"target":"demo"}"#;

    /// Where a search term is found in one event, as `(column, position)`.
    fn found(line: &str, term: &str) -> Vec<(Column, usize)> {
        let model = model(&[line]);
        find_text(&model, &model.events()[0], term)
            .into_iter()
            .map(|f| (f.column, f.position))
            .collect()
    }

    #[test]
    fn a_search_reads_the_fields_an_event_carries() {
        // The point of it: a field is not a column until it is asked for by
        // name, and a term has to find one whether or not it has been.
        let model = model(&[WARNING, WITH_FIELDS]);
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
        // Nothing reads this yet; it is kept for the mark which will be drawn
        // under the term in the table.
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
        // somewhere a mark will have to go.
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
        let model = model(&[WARNING, WITH_FIELDS]);
        assert_eq!(searched(&model, ""), ["slow query", "handled"]);
        assert!(found(WITH_FIELDS, "").is_empty());
    }

    #[test]
    fn a_search_reads_the_source_and_thread_columns_too() {
        // Every column is searched, not only the displayed ones, so a term
        // finds an event by a file it is nowhere on the screen.
        let model = model(&[WARNING, AT_LINE_9, AT_LINE_100]);
        assert_eq!(searched(&model, "src/lib.rs"), ["late line"]);
        assert_eq!(searched(&model, "worker"), ["early line"]);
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
