use crate::session::joined;
use crate::{
    UserError,
    cmd::{
        CmdState, Column, Command, Shorthand,
        args::{ParsedArg, ParsedArgKind, shown},
        cmds::{
            Named, column_candidates, complete_word, parse_columns, parse_signed_columns,
            split_sign, typed as typed_text, typed_word,
        },
        column_text,
    },
    data::{equivalence::Equivalences, model::Model},
    input::InputSource,
    session::{Completion, Session, State},
};

impl Command {
    pub const fn columns() -> Self {
        Command {
            name: "columns",
            aliases: &["cols"],
            help: concat!(
                "Manage the displayed columns.

`COL`: the name of a column or `field(NAME)` or `group(ID)`.

`+COL`: shows a column.
`-COL`: hides a column.
`((COL,)*)`: sets the displayed columns.
`eq FIELD1 == FIELD2`: treats two field names as equivalent.
`pr STRUCT`: treats fields `STRUCT.f` and `f` as equivalent for any `f`.

If used with no arguments, resets the displayed columns. If used with `eq` or `pr` with nothing after it, clears the equivalences or projections. Use `reset columns` to clear all three.

",
                available_columns!()
            ),
            signature: "columns [+COL | -COL | `(` (COL,)* `)` | eq FIELD1 == FIELD2 | pr STRUCT]",
            historic: true,
            state: Some(CmdState {
                show: show_state,
                reset: |state| {
                    state.columns = State::default().columns;
                    state.equivalences = Equivalences::default();
                },
            }),
            shorthand: Shorthand::Abbrev,
            exec: columns,
            complete_arg,
        }
    }
}

fn complete_arg(
    model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    if let Some(keyword) = before.first().and_then(ParsedArg::unquoted) {
        return complete_equivalence(model, keyword, index, arg);
    }

    let arg = match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => &a.text,
        // A group reaches here while it is still open, which is what a
        // half-typed one looks like: `columns (time me`. The names in a group
        // carry no sign -- `(+time)` is not a set of columns -- so only the
        // names themselves are offered inside one.
        Some(ParsedArgKind::Group(group)) => {
            return super::complete_column_group(model, group, |typed| match split_sign(typed) {
                ("", _) => column_candidates(typed),
                _ => Vec::new(),
            });
        }
        // A call reaches here while its `(` is still open, the same way a
        // group does: `columns +f(co` is a field name being typed.
        Some(ParsedArgKind::Call(name, args)) => {
            return super::complete_field_call(model, name, args).into();
        }
        None => "",
        _ => return Completion::None,
    };

    // A bare name is none of the forms an argument takes, so what is offered
    // for nothing typed is the start of each of them: a sign or a paren, which
    // the rest of the argument follows without a space. A name half typed
    // without a sign is offered with each sign, rather than replaced by one.
    match split_sign(arg) {
        ("", "") => ["+", "-", "(", "eq ", "pr "]
            .map(str::to_owned)
            .to_vec()
            .into(),
        ("", _) => column_candidates(&format!("+{arg}"))
            .into_iter()
            .chain(column_candidates(&format!("-{arg}")))
            .chain(
                [EQ, PR]
                    .into_iter()
                    .filter(|s| s.starts_with(arg))
                    .map(|s| format!("{s} ")),
            )
            .collect::<Vec<_>>()
            .into(),
        _ => column_candidates(arg).into(),
    }
}

const EQ: &str = "eq";
const PR: &str = "pr";

/// The rest of `eq FIELD == FIELD`, or the `STRUCT` of `pr STRUCT`, after
/// `keyword` as the first argument.
fn complete_equivalence(
    model: &Model,
    keyword: &str,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let typed = typed_word(arg);
    let fields = model.field_names();
    match (keyword, index) {
        (EQ, 1 | 3) => complete_word(typed, fields.iter().map(|f| typed_text(f))),
        (EQ, 2) => complete_word(typed, ["=="]),
        // A struct is the part of a dotted field name in front of a dot.
        (PR, 1) => {
            let mut structs: Vec<String> = fields
                .iter()
                .flat_map(|f| f.match_indices('.').map(|(i, _)| typed_text(&f[..i])))
                .collect();
            structs.sort();
            structs.dedup();
            complete_word(typed, structs)
        }
        _ => Completion::None,
    }
}

fn columns(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let state = &mut session.state;
    if let Some(first) = args.first()
        && let ParsedArgKind::Atom(a) = &first.kind
        && !a.quoted
        && (a.text == EQ || a.text == PR)
    {
        return equivalence(&mut state.equivalences, first, &a.text, &args[1..]);
    }
    if let Some(extra) = args.get(1) {
        return Err(extra.unexpected());
    }
    match args.first() {
        None => state.columns = State::default().columns,
        Some(arg) => match &arg.kind {
            // A call names a column too -- `field(count)` -- and names it with
            // the same text `Column` reads, sign and all; see `column_text`.
            ParsedArgKind::Atom(..) | ParsedArgKind::Call(..) => {
                let (name, pos, width) =
                    column_text(arg).expect("an atom or a call names a column");
                // The forms an argument can take are a list to pick from
                // rather than part of the sentence, so they are suggestions
                // and get a line of their own.
                if split_sign(&name).0.is_empty() {
                    return Err(arg
                        .error(format!("Unexpected argument: {}", shown(&name)))
                        .suggesting(
                            "expected one of",
                            [
                                "`+COL`",
                                "`-COL`",
                                "`((COL,)*)`",
                                "`eq FIELD == FIELD`",
                                "`pr STRUCT`",
                            ]
                            .map(str::to_owned)
                            .to_vec(),
                        ));
                }
                match parse_signed_columns(&session.model, &name, pos, width)? {
                    ("+", Named::Column(col)) if state.columns.contains(&col) => {
                        return Err(arg.error(format!("Column already displayed: {col}")));
                    }
                    ("+", Named::Column(col)) => state.columns.push(col),
                    (_, Named::Column(col)) if !state.columns.contains(&col) => {
                        return Err(arg.error(format!("Column not displayed: {col}")));
                    }
                    (_, Named::Column(col)) => state.columns.retain(|c| *c != col),
                    // The fields of a group are added where they are missing
                    // and taken away where they are shown: only a line which
                    // would change nothing at all is a mistake.
                    ("+", Named::Group(id, cols)) => {
                        let missing: Vec<Column> = cols
                            .into_iter()
                            .filter(|c| !state.columns.contains(c))
                            .collect();
                        if missing.is_empty() {
                            return Err(arg.error(format!(
                                "Every field of the group `{}` is already displayed",
                                shown(&id)
                            )));
                        }
                        state.columns.extend(missing);
                    }
                    (_, Named::Group(id, cols)) => {
                        if !state.columns.iter().any(|c| cols.contains(c)) {
                            return Err(arg.error(format!(
                                "No field of the group `{}` is displayed",
                                shown(&id)
                            )));
                        }
                        state.columns.retain(|c| !cols.contains(c));
                    }
                }
            }
            ParsedArgKind::Group(args) => {
                let mut cols: Vec<Column> = Vec::new();
                for a in args {
                    let Some((name, pos, width)) = column_text(a) else {
                        return Err(a.unexpected());
                    };
                    match parse_columns(&session.model, &name, pos, width)? {
                        Named::Column(col) if cols.contains(&col) => {
                            return Err(a.error(format!("Duplicate column: {col}")));
                        }
                        Named::Column(col) => cols.push(col),
                        // A field already in the set is where it was put: a
                        // group is a way of naming many fields at once, and
                        // some of them may have been named already.
                        Named::Group(_, fields) => {
                            for field in fields {
                                if !cols.contains(&field) {
                                    cols.push(field);
                                }
                            }
                        }
                    }
                }
                state.columns = cols;
            }
            ParsedArgKind::Pair(_) | ParsedArgKind::Path(_) => {
                return Err(arg.unexpected());
            }
        },
    }

    Ok(())
}

/// `columns eq A == B` and `columns pr STRUCT`; `keyword` is the `eq` or
/// `pr`, and on its own clears what it declares.
fn equivalence(
    equivalences: &mut Equivalences,
    keyword: &ParsedArg,
    word: &str,
    rest: &[ParsedArg],
) -> Result<(), UserError> {
    let name = |arg: &ParsedArg| match &arg.kind {
        ParsedArgKind::Atom(a) => Ok(a.text.clone()),
        _ => Err(arg.error(format!("Expected a field name, found {arg}"))),
    };
    let is_eq = |arg: &ParsedArg| matches!(&arg.kind, ParsedArgKind::Atom(a) if !a.quoted && a.text == "==");
    match (word, rest) {
        ("eq", []) => equivalences.clear_pairs(),
        (_, []) => equivalences.clear_projections(),
        ("eq", [a, eq, b]) if is_eq(eq) => {
            equivalences
                .add_pair(name(a)?, name(b)?)
                .map_err(UserError::Other)?;
        }
        ("eq", _) => return Err(keyword.error("Expected `eq FIELD == FIELD`".to_owned())),
        (_, [s]) => equivalences
            .add_projection(name(s)?)
            .map_err(UserError::Other)?,
        (_, [_, extra, ..]) => {
            return Err(extra.unexpected());
        }
    }
    Ok(())
}

/// The displayed columns and the equivalences, for `show`.
fn show_state(state: &State) -> String {
    let columns = match state.columns.is_empty() {
        true => "Columns: none".to_owned(),
        false => format!("Columns: {}", joined(&state.columns, ", ")),
    };
    match state.equivalences.is_empty() {
        true => columns,
        false => format!("{columns}; {}", state.equivalences),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::{exec, exec_args};
    use crate::input::InputSource;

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
        assert_eq!(error_span("(time level time)"), Some((12, 4)));
        // A pair carries no position, so there is nothing to point at.
        assert_eq!(error_span("n: v"), None);
    }

    #[test]
    fn a_second_columns_argument_is_an_error() {
        // Dropping it silently would leave the user thinking it was shown.
        assert_eq!(error_span("+level +target"), Some((7, 7)));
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
            Some(
                "- expected one of: `+COL`, `-COL`, `((COL,)*)`, `eq FIELD == FIELD`, `pr STRUCT`"
                    .to_owned()
            )
        );
    }

    #[test]
    fn the_columns_outside_the_default_set_can_be_added() {
        // None of the four are displayed to begin with, so each is reached by
        // asking for it -- and `thread_name` has to survive being tokenised.
        let state = exec_args(&Command::columns(), "+thread_name")
            .unwrap()
            .state;
        assert_eq!(state.columns.last(), Some(&Column::ThreadName));

        let state = exec_args(&Command::columns(), "(filename line)")
            .unwrap()
            .state;
        assert_eq!(state.columns, [Column::Filename, Column::Line]);
    }

    #[test]
    fn a_field_column_is_added_and_taken_away_by_name() {
        // `field(count)` is one argument, the sign included, so the sign is
        // read off it the way it is off a word.
        let mut session = exec_args(&Command::columns(), "+field(count)").unwrap();
        assert_eq!(
            session.state.columns.last(),
            Some(&Column::Field("count".to_owned()))
        );

        // Taking it away again needs the same name, since that is the only
        // name it has.
        exec(&mut session, &Command::columns(), "-field(count)").unwrap();
        assert!(
            !session
                .state
                .columns
                .contains(&Column::Field("count".to_owned()))
        );

        // And a set can be given as a group of them.
        let state = exec_args(&Command::columns(), "(message f(count))")
            .unwrap()
            .state;
        assert_eq!(
            state.columns,
            [Column::Message, Column::Field("count".to_owned())]
        );
    }

    #[test]
    fn columns_on_its_own_resets_the_displayed_columns_but_not_the_equivalences() {
        let mut session = exec_args(&Command::columns(), "eq a == b").unwrap();
        exec(&mut session, &Command::columns(), "pr s").unwrap();
        session.state.columns = vec![Column::Level];
        exec(&mut session, &Command::columns(), "").unwrap();
        assert_eq!(session.state.columns, State::default().columns);
        assert!(!session.state.equivalences.is_empty());
    }

    #[test]
    fn equivalences_and_projections_are_added_shown_and_cleared() {
        let mut session = exec_args(&Command::columns(), "(time message)").unwrap();
        exec(&mut session, &Command::columns(), "eq a == b").unwrap();
        exec(&mut session, &Command::columns(), "eq 'c d'==b").unwrap();
        exec(&mut session, &Command::columns(), "pr s.t").unwrap();
        assert_eq!(
            show_state(&session.state),
            "Columns: time, message; equivalent: a == b, c d == b; projected: s.t"
        );

        // Each of `eq` and `pr` on its own clears only what it declares.
        exec(&mut session, &Command::columns(), "pr").unwrap();
        assert_eq!(
            show_state(&session.state),
            "Columns: time, message; equivalent: a == b, c d == b"
        );
        exec(&mut session, &Command::columns(), "eq").unwrap();
        assert_eq!(show_state(&session.state), "Columns: time, message");
    }

    #[test]
    fn an_equivalence_must_be_written_as_two_names_and_an_eqeq() {
        for args in ["eq a", "eq a b", "eq a != b", "eq a == b c"] {
            assert_eq!(error_span(args), Some((0, 2)), "{args}");
        }
        assert_eq!(error_span("pr a b"), Some((5, 1)));
        assert_eq!(error_span("eq a == (b)"), None);
    }

    #[test]
    fn reset_columns_clears_the_equivalences_too() {
        let mut session = exec_args(&Command::columns(), "eq a == b").unwrap();
        exec(&mut session, &Command::columns(), "pr s").unwrap();
        (Command::columns().state.unwrap().reset)(&mut session.state);
        assert_eq!(session.state.equivalences, Equivalences::default());
    }

    /// Run `columns` with each of `lines` in turn, in a session which has
    /// read [`grouped_model`](crate::cmd::cmds::grouped_model) and shows
    /// `start`: the columns it ends up showing, or the first error.
    fn displayed(start: Vec<Column>, lines: &[&str]) -> Result<Vec<Column>, String> {
        let mut session = Session::new(InputSource::None, crate::cmd::cmds::grouped_model(), None);
        session.state.columns = start;
        for line in lines {
            exec(&mut session, &Command::columns(), line).map_err(|e| e.message().to_owned())?;
        }
        Ok(session.state.columns)
    }

    fn field(name: &str) -> Column {
        Column::Field(name.to_owned())
    }

    #[test]
    fn adding_a_group_adds_the_fields_it_does_not_already_show() {
        // After what is shown, in alphabetical order, and a field shown
        // already stays where it was.
        assert_eq!(
            displayed(vec![field("y"), Column::Message], &["+group(foo.2)"]),
            Ok(vec![field("y"), Column::Message, field("a")])
        );
        assert_eq!(
            displayed(vec![field("x")], &["+group(foo.1)"]),
            Err("Every field of the group `foo.1` is already displayed".to_owned())
        );
    }

    #[test]
    fn removing_a_group_removes_the_fields_of_it_which_are_shown() {
        assert_eq!(
            displayed(
                vec![field("a"), Column::Message, field("y")],
                &["-group(foo.2)"]
            ),
            Ok(vec![Column::Message])
        );
        // One shown field is enough for the line to do something.
        assert_eq!(displayed(vec![field("path")], &["-g(load)"]), Ok(vec![]));
        assert_eq!(
            displayed(vec![Column::Message], &["-group(load)"]),
            Err("No field of the group `load` is displayed".to_owned())
        );
        assert_eq!(
            displayed(vec![], &["+group(foo)"]).unwrap_err(),
            "more than one group has the id `foo`, so it needs a number: `foo.1`, `foo.2`"
        );
    }

    #[test]
    fn a_group_in_a_set_is_its_fields() {
        // A field named before the group is not named again by it.
        assert_eq!(
            displayed(vec![], &["(time field(size) group(load) message)"]),
            Ok(vec![
                Column::Time,
                field("size"),
                field("path"),
                Column::Message
            ])
        );
    }
}
