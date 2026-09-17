use crate::{
    InputError, UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind},
    },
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

Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
  ",
            signature: "sort [[+|-]?COL | ([+|-]?COL,*)]",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &sort,
            complete_arg: &complete_arg,
        }
    }
}

fn complete_arg(index: usize, arg: Option<&ParsedArg>) -> Completion {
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
            return super::complete_column_group(group, column_candidates);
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
        .collect()
}

fn sort(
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
        Some(ParsedArgKind::Atom(a)) => {
            state.sort = vec![parse_sort_column(&a.text, a.position as usize)?]
        }
        Some(ParsedArgKind::Group(args)) => {
            // The argument each column was read from is carried along
            // with it, so that the second of two can be pointed at
            // rather than only named.
            let cols = args
                .iter()
                .map(|a| {
                    let ParsedArgKind::Atom(atom) = &a.kind else {
                        return Err(a.error(format!("Unexpected argument: `{a}`")));
                    };
                    Ok((parse_sort_column(&atom.text, atom.position as usize)?, a))
                })
                .collect::<Result<Vec<((Column, Order), &ParsedArg)>, UserError>>()?;

            for (i, ((col, _), arg)) in cols.iter().enumerate() {
                if cols[..i].iter().any(|((c, _), _)| c == col) {
                    return Err(arg.error(format!("Duplicate sort column: `{col}`")));
                }
            }
            state.sort = cols.into_iter().map(|(col, _)| col).collect();
        }
        Some(p @ ParsedArgKind::Pair(_)) => {
            return Err(UserError::Other(format!("Unexpected argument: `{p}`")));
        }
    }

    Ok((state, view))
}

/// One sort column, read from `COL`, `+COL` or `-COL`.
fn parse_sort_column(arg: &str, position: usize) -> Result<(Column, Order), UserError> {
    match arg.strip_prefix('-') {
        Some(name) => Ok((
            name.parse()
                .map_err(|s| InputError::new(position + 1, name.chars().count(), s))?,
            Order::Descending,
        )),
        // `+` is allowed but says nothing: ascending is the default.
        None => match arg.strip_prefix('+') {
            Some(name) => Ok((
                name.parse()
                    .map_err(|s| InputError::new(position + 1, name.chars().count(), s))?,
                Order::Ascending,
            )),
            None => Ok((
                arg.parse()
                    .map_err(|s| InputError::new(position, arg.chars().count(), s))?,
                Order::Ascending,
            )),
        },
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
            State::default(),
            view_state,
            parse_args(args).expect("the arguments parse"),
        )
    }

    /// The message a line puts in the status bar.
    fn message(command: &Command, args: &str) -> String {
        exec_args(command, args).unwrap().1.status.display()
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
    fn a_sort_error_points_at_the_column_it_is_about() {
        // The name alone, without the sign: the sign is not what is wrong
        // with `-thread`.
        assert_eq!(error_span("-thread"), Some((1, 6)));
        assert_eq!(error_span("(time thread)"), Some((6, 6)));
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
        let view = (Command::sort().exec)(state, view, Vec::new()).unwrap().1;
        assert!(
            view.status.display().contains("No sort order"),
            "{}",
            view.status.display()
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
    fn a_word_which_is_no_column_is_reported_with_the_word() {
        for args in ["thread", "(time thread)"] {
            let Err(error) = exec_args(&Command::sort(), args) else {
                panic!("`thread` is no column");
            };
            assert_eq!(error.message(), "no column named `thread`", "`sort {args}`");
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
        let view = (Command::sort().exec)(state, view, Vec::new()).unwrap().1;
        assert!(
            view.status
                .display()
                .contains("Current sort order: -level, time."),
            "{}",
            view.status.display()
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

    #[test]
    fn a_sign_with_no_column_after_it_is_an_error() {
        // The sign is stripped and what is left has to name a column; `-` on
        // its own leaves nothing. (A sign in the middle of a word does not
        // reach here at all -- the argument parser rejects it first.)
        for args in ["-", "+", "-thread"] {
            assert!(exec_args(&Command::sort(), args).is_err(), "`sort {args}`");
        }
        let Err(error) = exec_args(&Command::sort(), "-thread") else {
            panic!("`thread` is no column");
        };
        assert_eq!(error.message(), "no column named `thread`");
    }
}
