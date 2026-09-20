use crate::{
    InputError, UserError,
    cmd::{
        Column, Command,
        args::{Atom, ParsedArg, ParsedArgKind, Symbol},
        column_text,
        predicate::{Atom as PredicateAtom, Predicate},
    },
    data::model::Model,
    session::{Completion, Order, State, ViewState},
};

impl Command {
    pub const fn sort() -> Self {
        Command {
            name: "sort",
            aliases: &[],
            help: "Define the sort order of events.

COL: the name of a column.

With one or many columns, defines the current sort order. With no columns as arguments, displays the current sort order.

Use `+` to indicate ascending order (the default) and `-` to indicate descending order.

Use `!` after a column name to filter out rows where the column is missing.

Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
  - `filename`
  - `line`
  - `thread_name`
  - `thread_id`
  - `location` - `filename:line`
  - `thread` - either `thread_name` or `thread_id`.
  - `field(NAME)` - a custom field called NAME.
  ",
            signature: "sort [[+|-]?COL[!]? | ([+|-]?COL[!]?,*)]",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &sort,
            complete_arg: &complete_arg,
        }
    }
}

fn complete_arg(model: &Model, index: usize, arg: Option<&ParsedArg>) -> Completion {
    if index > 0 {
        return Completion::None;
    }

    let arg = match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => &a.text,
        // A group reaches here while it is still open, which is what a
        // half-typed one looks like: `sort (time -me`. Each name in a group
        // takes a sign of its own, so the word being finished is completed the
        // way a lone argument is.
        Some(ParsedArgKind::Group(group)) => {
            return super::complete_column_group(model, group, column_candidates);
        }
        // A call reaches here while its `(` is still open, the same way a
        // group does: `sort -f(co` is a field name being typed.
        Some(ParsedArgKind::Call(name, args)) => {
            let names = super::complete_field_call(model, name, args);
            return match names.is_empty() {
                true => Completion::None,
                false => Completion::Suggestions(names),
            };
        }
        None => "",
        _ => return Completion::None,
    };

    let candidates = if arg.is_empty() {
        // The forms an argument can take, as well as the names: `(` opens a
        // set and a sign turns one column around, and neither is reachable
        // from a bare name.
        column_candidates("")
            .into_iter()
            .chain(["+".to_owned(), "-".to_owned(), "(".to_owned()])
            .collect()
    } else {
        column_candidates(arg)
    };

    if candidates.is_empty() {
        Completion::None
    } else {
        Completion::Suggestions(candidates)
    }
}

/// The column names a word could be finished as, with its sign carried along:
/// `-me` is finished as `-message`, since the sign is part of what was typed
/// and a candidate replaces the whole of it.
///
/// Each of them ends in a space: the name is finished, so what the user types
/// next is the next column rather than more of this one. The signs and the `(`
/// offered alongside them are not, since they are the start of an argument
/// rather than the whole of one.
fn column_candidates(typed: &str) -> Vec<String> {
    let (sign, name) = match typed.starts_with(['+', '-']) {
        true => typed.split_at(1),
        false => ("", typed),
    };
    Column::ALL
        .iter()
        .filter_map(|c| {
            let s = c.to_string();
            s.starts_with(name).then(|| format!("{sign}{s} "))
        })
        // A field column is named by a call rather than by a word, so what is
        // offered is the start of one.
        .chain(super::field_call_candidate(name).map(|c| format!("{sign}{c}")))
        .collect()
}

fn sort(
    _model: &Model,
    mut state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    match args.first().map(|a| &a.kind) {
        None if state.sort.is_empty() => {
            view.status.set_message("No sort order.".to_owned());
        }
        None => {
            view.status
                .set_message(format!("Current sort order: {}.", sort_list(&state.sort)));
        }
        // A call names a column too -- `field(count)` -- and names it with the
        // same text `Column` reads, sign and all; see `column_text`.
        Some(ParsedArgKind::Atom(..) | ParsedArgKind::Call(..)) => {
            if let ParsedArgKind::Atom(a) = &args[0].kind
                && is_bang(a)
            {
                return Err(args[0].error("`!` has to follow a column name".to_owned()));
            }
            // A lone column is read from the first argument only, so the `!`
            // which marks it is the second: `sort time !` is `sort time!`,
            // since the argument parser reads the two the same way.
            let required = matches!(
                args.get(1).map(|a| &a.kind),
                Some(ParsedArgKind::Atom(m)) if is_bang(m)
            );
            let (name, pos, width) =
                column_text(&args[0]).expect("an atom or a call names a column");
            let column = parse_sort_column(&name, pos, width)?;
            // The columns the last `sort` line required go with it: what is
            // left out is part of the order which is being replaced, not part
            // of the filter the user asked for.
            state.sort_filters.clear();
            if required {
                require_column(&mut state, column.0.clone());
            }
            state.sort = vec![column];
        }
        Some(ParsedArgKind::Group(args)) => {
            // The argument each column was read from is carried along
            // with it, so that the second of two can be pointed at
            // rather than only named.
            let mut cols: Vec<((Column, Order), bool, &ParsedArg)> = Vec::new();
            for a in args {
                if let ParsedArgKind::Atom(atom) = &a.kind
                    && is_bang(atom)
                {
                    // A `!` is an argument of its own, so it marks the column
                    // in front of it; there has to be one.
                    let Some((_, required, _)) = cols.last_mut() else {
                        return Err(a.error("`!` has to follow a column name".to_owned()));
                    };
                    *required = true;
                    continue;
                }
                let Some((name, pos, width)) = column_text(a) else {
                    return Err(a.error(format!("Unexpected argument: `{a}`")));
                };
                cols.push((parse_sort_column(&name, pos, width)?, false, a));
            }

            for (i, ((col, _), _, arg)) in cols.iter().enumerate() {
                if cols[..i].iter().any(|((c, _), _, _)| c == col) {
                    return Err(arg.error(format!("Duplicate sort column: `{col}`")));
                }
            }
            state.sort_filters.clear();
            for ((col, _), required, _) in &cols {
                if *required {
                    require_column(&mut state, col.clone());
                }
            }
            state.sort = cols.into_iter().map(|(col, _, _)| col).collect();
        }
        Some(p @ ParsedArgKind::Pair(_)) => {
            return Err(UserError::Other(format!("Unexpected argument: `{p}`")));
        }
    }

    Ok((state, view))
}

/// One sort column, read from `COL`, `+COL` or `-COL`.
///
/// The span is passed in rather than measured off the name, for the reason
/// `columns::parse_column` takes one: what a column reads as is not always
/// the text it was typed as.
fn parse_sort_column(
    arg: &str,
    position: usize,
    width: usize,
) -> Result<(Column, Order), UserError> {
    // Past the sign, which is one character of the argument and no part of
    // the name.
    let (name, position, width) = match arg.starts_with(['+', '-']) {
        true => (&arg[1..], position + 1, width.saturating_sub(1)),
        false => (arg, position, width),
    };
    let order = match arg.starts_with('-') {
        true => Order::Descending,
        // `+` is allowed but says nothing: ascending is the default.
        false => Order::Ascending,
    };

    match name.parse() {
        Ok(column) => Ok((column, order)),
        Err(s) => Err(InputError::new(position, width.max(1), s).into()),
    }
}

/// Whether an argument is the `!` which marks the column before it.
///
/// `!` is a symbol, so the argument parser splits `time!` into the two
/// arguments `time` and `!` however it was spaced. A quoted `'!'` is a string
/// the user typed the quotes of, so it is not the marker.
fn is_bang(atom: &Atom) -> bool {
    !atom.quoted && atom.text == "!"
}

/// Ask for the events which have a value in `column`, which is what a `!`
/// after a column name says.
///
/// Kept beside the filter rather than written into it: `sort` says what to
/// sort by, so the line is one more thing to leave out and not an answer to
/// whatever `filter` was asked for, and the next `sort` line takes it away
/// again. Nothing is added for a column the filter already requires -- the
/// table would be no different, and the summary would say it twice.
fn require_column(state: &mut State, column: Column) {
    let required = Predicate::Atom(PredicateAtom::Column(column.clone()));
    if let Some(filter) = &state.filter
        && is_conjunct(filter, &required)
    {
        return;
    }
    // No check for a column already here: a column named twice in one line
    // is an error before this is reached.
    state.sort_filters.push(column);
}

/// Whether `predicate` already says `needle`, as one of the things it joins
/// with `&`. Only `&`: a branch of an `|` may or may not be tested, so it
/// says nothing about what every event which passes has.
fn is_conjunct(predicate: &Predicate, needle: &Predicate) -> bool {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            is_conjunct(lhs, needle) || is_conjunct(rhs, needle)
        }
        p => p == needle,
    }
}

/// Sort columns as a comma-separated list, written the way `sort` reads them
/// back, so what is reported can be typed in again.
fn sort_list(columns: &[(Column, Order)]) -> String {
    columns
        .iter()
        .map(|(c, o)| format!("{}{c}", o.prefix()))
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;
    use crate::{data::display::Data, input::InputSource};

    /// Run a command with the arguments a typed line would have carried it.
    fn exec_args(command: &Command, args: &str) -> Result<(State, ViewState), UserError> {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        (command.exec)(
            &Model::new(),
            State::default(),
            view_state,
            parse_args(args).expect("the arguments parse"),
        )
    }

    /// The message a line puts in the status bar.
    fn message(command: &Command, args: &str) -> String {
        exec_args(command, args).unwrap().1.status.message()
    }

    /// The sort order a line leaves behind.
    fn sorted(args: &str) -> Vec<(Column, Order)> {
        exec_args(&Command::sort(), args)
            .unwrap_or_else(|e| panic!("`sort {args}` failed: {e}"))
            .0
            .sort
    }

    /// The span an error points at, for the errors which point at one.
    fn error_span(args: &str) -> Option<(usize, usize)> {
        match exec_args(&Command::sort(), args) {
            Ok(_) => panic!("`sort {args}` did not fail"),
            Err(UserError::InputError(e) | UserError::UnclosedParen(e, _)) => Some(e.span()),
            Err(UserError::Other(_)) => None,
        }
    }

    #[test]
    fn a_column_name_with_an_underscore_is_one_word() {
        // `thread_name` reaches the command as one argument rather than as
        // `thread`, an unexpected character and `name`.
        assert_eq!(
            sorted("thread_name"),
            [(Column::ThreadName, Order::Ascending)]
        );
        assert_eq!(
            sorted("(-thread_id line)"),
            [
                (Column::ThreadId, Order::Descending),
                (Column::Line, Order::Ascending)
            ]
        );
    }

    #[test]
    fn a_field_column_can_be_sorted_by() {
        let count = Column::Field("count".to_owned());
        assert_eq!(sorted("field(count)"), [(count.clone(), Order::Ascending)]);
        assert_eq!(
            sorted("-field(count)"),
            [(count.clone(), Order::Descending)]
        );
        assert_eq!(
            sorted("(time fie(count))"),
            [
                (Column::Time, Order::Ascending),
                (count.clone(), Order::Ascending)
            ]
        );
        // The `!` which asks for the events which have one is an argument of
        // its own, so it follows a call the way it follows a word.
        assert_eq!(sort_filters("field(count)!"), [count]);
    }

    #[test]
    fn a_sort_error_points_at_the_column_it_is_about() {
        // The name alone, without the sign: the sign is not what is wrong
        // with `-origin`.
        assert_eq!(error_span("-origin"), Some((1, 6)));
        assert_eq!(error_span("(time origin)"), Some((6, 6)));
        // The second of the two, since the first one is the one which set the
        // order and the second is the one which adds nothing.
        assert_eq!(error_span("(time level time)"), Some((12, 4)));
        // A pair carries no position, so there is nothing to point at.
        assert_eq!(error_span("n: v"), None);
    }

    #[test]
    fn sort_on_its_own_reports_the_order() {
        // The default order, since nothing has changed it.
        assert!(
            message(&Command::sort(), "").contains("Current sort order: time, span."),
            "{}",
            message(&Command::sort(), "")
        );
    }

    #[test]
    fn sort_on_its_own_says_so_when_there_is_no_order() {
        // "Current sort order: ." would read as a bug rather than as an
        // answer, and the empty order is reachable -- `sort ()` sets it.
        let (state, view) = exec_args(&Command::sort(), "()").unwrap();
        let view = (Command::sort().exec)(&Model::new(), state, view, Vec::new())
            .unwrap()
            .1;
        assert!(
            view.status.message().contains("No sort order"),
            "{}",
            view.status.message()
        );
    }

    #[test]
    fn a_single_sort_column_needs_no_parens() {
        assert_eq!(sorted("level"), [(Column::Level, Order::Ascending)]);
    }

    #[test]
    fn a_group_sets_the_whole_sort_order() {
        assert_eq!(
            sorted("(level time message)"),
            [
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
                (Column::Message, Order::Ascending)
            ]
        );
    }

    #[test]
    fn an_empty_group_clears_the_sort_order() {
        // The only way to ask for the events in the order they were read,
        // since `sort` with no arguments reports the order instead.
        assert!(sorted("()").is_empty());
    }

    #[test]
    fn a_repeated_sort_column_is_an_error() {
        // A column can only break a tie its first appearance has already
        // broken, so naming it twice is a typo, not an order.
        let Err(error) = exec_args(&Command::sort(), "(time level time)") else {
            panic!("`time` is named twice");
        };
        assert_eq!(error.message(), "Duplicate sort column: `time`");
    }

    #[test]
    fn a_call_is_pointed_at_over_what_was_typed_rather_than_what_it_reads_as() {
        // `g('a b')` is eight characters of line and reads as `g(a b)`, which
        // is six: a caret run measured off what it reads as would stop short
        // of what the user typed, in the middle of the quotes.
        assert_eq!(error_span("-g('a b')"), Some((1, 8)));
        assert_eq!(error_span("(time g('a b'))"), Some((6, 8)));
    }

    #[test]
    fn a_word_which_is_no_column_is_reported_with_the_word() {
        for args in ["origin", "(time origin)"] {
            let Err(error) = exec_args(&Command::sort(), args) else {
                panic!("`origin` is no column");
            };
            assert_eq!(error.message(), "no column named `origin`", "`sort {args}`");
        }
    }

    #[test]
    fn a_sort_argument_which_is_not_a_column_name_is_an_error() {
        for args in ["n: v", "(n: v)"] {
            assert!(exec_args(&Command::sort(), args).is_err(), "`sort {args}`");
        }
    }

    #[test]
    fn only_the_first_sort_argument_is_read() {
        // As `columns` does: a set is written with parens, and a second
        // argument is not one.
        assert_eq!(sorted("level message"), [(Column::Level, Order::Ascending)]);
    }

    #[test]
    fn sorting_by_a_column_does_not_display_it() {
        // The two sets are independent -- the events can be put in order by
        // something the table does not show.
        let (state, _) = exec_args(&Command::sort(), "date").unwrap();
        assert_eq!(state.sort, [(Column::Date, Order::Ascending)]);
        assert_eq!(state.columns, State::default().columns);
    }

    #[test]
    fn a_minus_reads_a_column_backwards() {
        assert_eq!(sorted("-level"), [(Column::Level, Order::Descending)]);
        assert_eq!(
            sorted("(-level time)"),
            [
                (Column::Level, Order::Descending),
                (Column::Time, Order::Ascending)
            ]
        );
    }

    #[test]
    fn a_plus_says_no_more_than_the_bare_name_does() {
        // Ascending is the default, so `+` is only there to be written
        // opposite a `-` -- it must not read as a different order.
        assert_eq!(sorted("+level"), sorted("level"));
        assert_eq!(sorted("(+level +time)"), sorted("(level time)"));
    }

    #[test]
    fn an_order_is_reported_the_way_it_is_typed() {
        // What is reported has to be what would set the same order again, so
        // the descending column keeps its `-` and the ascending one has none.
        let (state, view) = exec_args(&Command::sort(), "(-level time)").unwrap();
        let view = (Command::sort().exec)(&Model::new(), state, view, Vec::new())
            .unwrap()
            .1;
        assert!(
            view.status
                .message()
                .contains("Current sort order: -level, time."),
            "{}",
            view.status.message()
        );
    }

    #[test]
    fn a_column_is_a_duplicate_whichever_way_round_it_is_read() {
        // The second appearance still breaks no tie the first left, so the
        // direction does not make it a different column.
        let Err(error) = exec_args(&Command::sort(), "(time -time)") else {
            panic!("`time` is named twice");
        };
        assert_eq!(error.message(), "Duplicate sort column: `time`");
    }

    /// Everything a line leaves the table filtered by -- what `filter` holds
    /// and the columns the line required -- written the way it would be
    /// typed.
    fn filter(args: &str) -> Option<String> {
        exec_args(&Command::sort(), args)
            .unwrap_or_else(|e| panic!("`sort {args}` failed: {e}"))
            .0
            .filter_predicate()
            .map(|p| p.to_string())
    }

    /// The columns a line required, which is the half of the filter `sort`
    /// owns and takes away again.
    fn sort_filters(args: &str) -> Vec<Column> {
        exec_args(&Command::sort(), args)
            .unwrap_or_else(|e| panic!("`sort {args}` failed: {e}"))
            .0
            .sort_filters
    }

    #[test]
    fn a_bang_filters_out_the_events_missing_the_column() {
        // An atomic column is true of an event which has a value there, so
        // the filter to keep is the column itself.
        assert_eq!(filter("span!"), Some("span".to_owned()));
        // Spaced or not: `!` is a symbol, so the argument parser reads the
        // two the same way, and there is no way to tell them apart here.
        assert_eq!(filter("span !"), Some("span".to_owned()));
        assert_eq!(filter("-span!"), Some("span".to_owned()));
        // The sort order is the column, with the `!` saying nothing about it.
        assert_eq!(sorted("span!"), [(Column::Span, Order::Ascending)]);
        assert_eq!(sorted("-span!"), [(Column::Span, Order::Descending)]);
        // And a column with no `!` filters nothing.
        assert_eq!(filter("span"), None);
        // The `!` is kept as the column it named rather than written into
        // the filter, which is `filter`'s alone.
        assert_eq!(sort_filters("span!"), [Column::Span]);
        assert_eq!(sort_filters("span"), []);
    }

    #[test]
    fn a_bang_in_a_group_marks_only_the_column_in_front_of_it() {
        assert_eq!(filter("(time span! target)"), Some("span".to_owned()));
        assert_eq!(
            filter("(time span! target!)"),
            Some("span & target".to_owned())
        );
        assert_eq!(
            sorted("(time span! target)"),
            [
                (Column::Time, Order::Ascending),
                (Column::Span, Order::Ascending),
                (Column::Target, Order::Ascending)
            ]
        );
    }

    /// Run `sort` against a state whose filter is `filter`.
    fn exec_filtered(filter: &str, args: &str) -> State {
        let state = State {
            filter: Some(Predicate::parse(&parse_args(filter).unwrap()).unwrap()),
            ..State::default()
        };
        let view_state = ViewState::new(&InputSource::None, Data::None, &state);
        let args = parse_args(args).unwrap();
        (Command::sort().exec)(&Model::new(), state, view_state, args)
            .unwrap()
            .0
    }

    #[test]
    fn a_bang_narrows_the_filter_already_in_hand_without_touching_it() {
        // `sort` says what to sort by, so what `filter` was asked for is
        // still being asked for -- and is still what `filter` holds, so the
        // next `sort` line can take away its own half alone.
        let state = exec_filtered("level >= warn", "span!");
        assert_eq!(state.sort_filters, [Column::Span]);
        assert_eq!(
            state.filter.as_ref().map(|p| p.to_string()),
            Some("level >= \"warn\"".to_owned())
        );
        assert_eq!(
            state.filter_predicate().map(|p| p.to_string()),
            Some("(level >= \"warn\") & span".to_owned())
        );
    }

    #[test]
    fn a_column_the_filter_already_requires_is_not_required_twice_over() {
        // The table would be no different, and the summary would say it
        // twice.
        let state = exec_filtered("span & (level >= warn)", "span!");
        assert_eq!(state.sort_filters, []);
        assert_eq!(
            state.filter_predicate().map(|p| p.to_string()),
            Some("span & (level >= \"warn\")".to_owned())
        );

        // Only what the filter asks of every event it keeps: a column named
        // in one branch of an `|` may go untested, so it is still required.
        let state = exec_filtered("span | (level >= warn)", "span!");
        assert_eq!(state.sort_filters, [Column::Span]);
    }

    #[test]
    fn a_new_sort_order_takes_away_the_columns_the_last_one_required() {
        // The requirement came with the order, so it goes with it -- and
        // what `filter` was asked for stays.
        let state = exec_filtered("level >= warn", "span!");
        let view_state = ViewState::new(&InputSource::None, Data::None, &state);
        let args = parse_args("(time target)").unwrap();
        let (state, _) = (Command::sort().exec)(&Model::new(), state, view_state, args).unwrap();
        assert_eq!(state.sort_filters, []);
        assert_eq!(
            state.filter_predicate().map(|p| p.to_string()),
            Some("level >= \"warn\"".to_owned())
        );
    }

    #[test]
    fn sort_on_its_own_leaves_the_required_columns_alone() {
        // It reports the order rather than setting one, so there is no order
        // for the requirements to have come with.
        let state = exec_filtered("level >= warn", "span!");
        let view_state = ViewState::new(&InputSource::None, Data::None, &state);
        let (state, _) =
            (Command::sort().exec)(&Model::new(), state, view_state, Vec::new()).unwrap();
        assert_eq!(state.sort_filters, [Column::Span]);
    }

    #[test]
    fn a_bang_with_no_column_in_front_of_it_is_an_error() {
        for args in ["!", "(! time)", "!time"] {
            let Err(error) = exec_args(&Command::sort(), args) else {
                panic!("`sort {args}` has a `!` before its column");
            };
            assert_eq!(
                error.message(),
                "`!` has to follow a column name",
                "`sort {args}`"
            );
        }
    }

    #[test]
    fn a_sign_with_no_column_after_it_is_an_error() {
        // The sign is stripped and what is left has to name a column; `-` on
        // its own leaves nothing. (A sign in the middle of a word does not
        // reach here at all -- the argument parser rejects it first.)
        for args in ["-", "+", "-origin"] {
            assert!(exec_args(&Command::sort(), args).is_err(), "`sort {args}`");
        }
        let Err(error) = exec_args(&Command::sort(), "-origin") else {
            panic!("`origin` is no column");
        };
        assert_eq!(error.message(), "no column named `origin`");
    }
}
