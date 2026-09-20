use crate::{
    InputError, UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind, shown},
        column_text,
    },
    data::model::Model,
    session::{Completion, State, ViewState},
};

impl Command {
    pub const fn columns() -> Self {
        Command {
            name: "columns",
            aliases: &["cols"],
            help: "Manage the columns displayed in tables of events.

COL: the name of a column.

+COL: adds a column from the displayed set,
-COL: removes a column from the displayed set,
(COL,*): sets the displayed columns.
If used with no arguments, displays the current set of displayed columns.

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
            signature: "columns [+COL | -COL | (COL,*)]",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &columns,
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
        // half-typed one looks like: `columns (time me`. The names in a group
        // carry no sign -- `(+time)` is not a set of columns -- so only the
        // names themselves are offered inside one.
        Some(ParsedArgKind::Group(group)) => {
            return super::complete_column_group(model, group, |typed| {
                Column::ALL
                    .iter()
                    .filter_map(|c| {
                        let s = c.to_string();
                        s.starts_with(typed).then(|| format!("{s} "))
                    })
                    .collect()
            });
        }
        // A call reaches here while its `(` is still open, the same way a
        // group does: `columns +f(co` is a field name being typed.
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

    // A finished name is followed by a space, since there is nothing more to
    // type of it; a sign or a paren is not, since what comes after it is the
    // rest of the same argument.
    Completion::Suggestions(if arg.starts_with(['+', '-']) {
        let (sign, col) = arg.split_at(1);
        Column::ALL
            .iter()
            .filter_map(|c| {
                let s = c.to_string();
                s.starts_with(col).then(|| format!("{sign}{s} "))
            })
            // A field column is named by a call rather than by a word, so
            // what is offered is the start of one.
            .chain(super::field_call_candidate(col).map(|c| format!("{sign}{c}")))
            .collect()
    } else {
        vec!["+".to_owned(), "-".to_owned(), "(".to_owned()]
    })
}

// todo non-fatal errors should still render
fn columns(
    _model: &Model,
    mut state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    match args.first() {
        None => {
            view.status.set_message(format!(
                "Currently displayed columns: {}.",
                column_list(&state.columns)
            ));
        }
        Some(arg) => match &arg.kind {
            // A call names a column too -- `field(count)` -- and names it with
            // the same text `Column` reads, sign and all; see `column_text`.
            ParsedArgKind::Atom(..) | ParsedArgKind::Call(..) => {
                let (name, pos, width) =
                    column_text(arg).expect("an atom or a call names a column");
                // Past the sign, which is one character of the argument and
                // no part of the name.
                let (after_sign, width) = (pos + 1, width.saturating_sub(1));
                match name.chars().next() {
                    Some('+') => {
                        let col: Column = parse_column(&name[1..], after_sign, width)?;
                        if !state.columns.contains(&col) {
                            state.columns.push(col);
                        } else {
                            return Err(arg.error(format!("Column already displayed: {col}")));
                        }
                    }
                    Some('-') => {
                        let col: Column = parse_column(&name[1..], after_sign, width)?;
                        if !state.columns.contains(&col) {
                            return Err(arg.error(format!("Column not displayed: {col}")));
                        } else {
                            state.columns.retain(|c| *c != col);
                        }
                    }
                    // The forms an argument can take are a list to pick
                    // from rather than part of the sentence, so they are
                    // suggestions and get a line of their own.
                    _ => {
                        return Err(arg
                            .error(format!("Unexpected argument: {}", shown(&name)))
                            .suggesting(
                                "expected one of",
                                ["`+COL`", "`-COL`", "`(COL,*)`"]
                                    .map(str::to_owned)
                                    .to_vec(),
                            ));
                    }
                }
            }
            ParsedArgKind::Group(cols) => {
                let cols = cols
                    .iter()
                    .map(|a| {
                        let Some((name, pos, width)) = column_text(a) else {
                            return Err(a.error(format!("Unexpected argument: {a}")));
                        };
                        parse_column(&name, pos, width)
                    })
                    .collect::<Result<Vec<Column>, UserError>>()?;
                state.columns = cols;
            }
            ParsedArgKind::Pair(_) => {
                return Err(arg.error(format!("Unexpected argument: {arg}")));
            }
        },
    }

    Ok((state, view))
}

/// One column name, with the span it was typed over kept on the error so it
/// can be pointed at. `Column`'s own `FromStr` knows the name and nothing
/// about where it came from, so the span is added here.
///
/// The span is passed in rather than measured off the name: the name is the
/// column as it reads, which is not always the text the user typed -- a call
/// is written back out with its spacing and its quotes gone.
fn parse_column(name: &str, position: usize, width: usize) -> Result<Column, UserError> {
    name.parse()
        .map_err(|s| InputError::new(position, width.max(1), s).into())
}

/// Columns as a comma-separated list, for the commands which report the set
/// they hold.
fn column_list(columns: &[Column]) -> String {
    columns
        .iter()
        .map(ToString::to_string)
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

    /// The span an error points at, for the errors which point at one.
    fn error_span(args: &str) -> Option<(usize, usize)> {
        match exec_args(&Command::columns(), args) {
            Ok(_) => panic!("`columns {args}` did not fail"),
            Err(UserError::InputError(e) | UserError::UnclosedParen(e, _)) => Some(e.span()),
            Err(UserError::Other(_)) => None,
        }
    }

    #[test]
    fn a_columns_error_points_at_the_argument_it_is_about() {
        // The whole argument, sign and all, when the sign is part of what is
        // wrong: `time` is already displayed, so `+time` is what the user has
        // to look at.
        assert_eq!(error_span("+time"), Some((0, 5)));
        assert_eq!(error_span("-date"), Some((0, 5)));
        assert_eq!(error_span("time"), Some((0, 4)));
        // The name alone when the name is what is wrong.
        assert_eq!(error_span("-origin"), Some((1, 6)));
        assert_eq!(error_span("(time origin)"), Some((6, 6)));
        // A pair carries no position, so there is nothing to point at.
        assert_eq!(error_span("n: v"), None);
    }

    #[test]
    fn a_call_is_pointed_at_over_what_was_typed_rather_than_what_it_reads_as() {
        // `g('a b')` is eight characters of line and reads as `g(a b)`,
        // which is six: a caret run measured off what it reads as would stop
        // short of what the user typed, in the middle of the quotes.
        assert_eq!(error_span("+g('a b')"), Some((1, 8)));
        assert_eq!(error_span("(time g('a b'))"), Some((6, 8)));
        // And the sign is no part of the name, so the carets start past it.
        assert_eq!(error_span("-g(x)"), Some((1, 4)));
    }

    #[test]
    fn the_forms_an_argument_can_take_are_suggested_rather_than_said() {
        // A word with no sign on it is the case where the user has to be
        // shown what an argument looks like, and the three forms are a list to
        // pick from, so they are suggestions and not part of the sentence.
        let Err(error) = exec_args(&Command::columns(), "time") else {
            panic!("`time` names no form of argument");
        };
        assert_eq!(error.message(), "Unexpected argument: time");
        let UserError::InputError(error) = &error else {
            panic!("the argument is in the line: {error:?}");
        };
        assert_eq!(
            error.suggestion_line(),
            Some("- expected one of: `+COL`, `-COL`, `(COL,*)`".to_owned())
        );
    }

    #[test]
    fn the_columns_outside_the_default_set_can_be_added() {
        // None of the four are displayed to begin with, so each is reached by
        // asking for it -- and `thread_name` has to survive being tokenised.
        let state = exec_args(&Command::columns(), "+thread_name").unwrap().0;
        assert_eq!(state.columns.last(), Some(&Column::ThreadName));

        let state = exec_args(&Command::columns(), "(filename line)").unwrap().0;
        assert_eq!(state.columns, [Column::Filename, Column::Line]);
    }

    #[test]
    fn a_field_column_is_added_and_taken_away_by_name() {
        // `field(count)` is one argument, the sign included, so the sign is
        // read off it the way it is off a word.
        let state = exec_args(&Command::columns(), "+field(count)").unwrap().0;
        assert_eq!(
            state.columns.last(),
            Some(&Column::Field("count".to_owned()))
        );

        // Taking it away again needs the same name, since that is the only
        // name it has.
        let view_state = ViewState::new(&InputSource::None, Data::None, &state);
        let (state, _) = (Command::columns().exec)(
            &Model::new(),
            state,
            view_state,
            parse_args("-field(count)").unwrap(),
        )
        .unwrap();
        assert!(!state.columns.contains(&Column::Field("count".to_owned())));

        // And a set can be given as a group of them.
        let state = exec_args(&Command::columns(), "(message f(count))")
            .unwrap()
            .0;
        assert_eq!(
            state.columns,
            [Column::Message, Column::Field("count".to_owned())]
        );
    }

    #[test]
    fn columns_on_its_own_still_reports_its_own_set() {
        // `sort` reports the columns it holds in the same shape, from a list
        // helper of its own, so this is the check that this command reports
        // the displayed set rather than the sort order.
        assert!(
            message(&Command::columns(), "").contains("Currently displayed columns: time, message"),
            "{}",
            message(&Command::columns(), "")
        );
    }
}
