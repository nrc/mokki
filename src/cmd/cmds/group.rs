use crate::session::joined;
use crate::{
    UserError,
    cmd::{
        CmdState, Column, Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{Named, by_prefix, column_candidates, parse_columns},
        column_text,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, State, ViewMode},
};

impl Command {
    pub const fn group() -> Self {
        Command {
            name: "group",
            aliases: &[],
            help: concat!(
                "Group events by columns, or by the fields of a group of events.

`COL`: the name of a column, `field(NAME)`, or `group(ID)`.

With no argument, resets grouping.

",
                available_columns!()
            ),
            signature: "group [COL+]",
            historic: true,
            state: Some(CmdState {
                show: |state| match &state.view {
                    ViewMode::Grouped(columns) => format!("Grouped by: {}", joined(columns, ", ")),
                    _ => "Ungrouped".to_owned(),
                },
                reset: ungroup,
            }),
            shorthand: Shorthand::Abbrev,
            exec: group,
            complete_arg,
        }
    }
}

fn group(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let mut columns: Vec<Column> = Vec::new();
    for arg in &args {
        match parse_column(&session.model, arg)? {
            Named::Column(column) if columns.contains(&column) => {
                return Err(arg.error(format!("Duplicate column: `{column}`")));
            }
            Named::Column(column) => columns.push(column),
            // A field already there is where it was put, as in `columns`.
            Named::Group(_, fields) => {
                for field in fields {
                    if !columns.contains(&field) {
                        columns.push(field);
                    }
                }
            }
        }
    }
    match columns.is_empty() {
        true => ungroup(&mut session.state),
        false => session.state.set_view(ViewMode::Grouped(columns)),
    }
    Ok(())
}

/// Back to the events view if it is grouped; the spans view is not.
fn ungroup(state: &mut State) {
    if matches!(state.view, ViewMode::Grouped(_)) {
        state.view = ViewMode::Events;
    }
}

/// The columns an argument groups by: one column, named by a prefix -- `lev` is
/// `level` -- or a call, which is a field or the fields of a `group(ID)`.
fn parse_column(model: &Model, arg: &ParsedArg) -> Result<Named, UserError> {
    if let ParsedArgKind::Atom(Atom { text, .. }) = &arg.kind {
        let columns: Vec<(String, Column)> = Column::ALL
            .iter()
            .map(|c| (c.to_string(), c.clone()))
            .collect();
        return by_prefix(arg, text, &columns, "a column").map(Named::Column);
    }
    let Some((name, position, width)) = column_text(arg) else {
        return Err(arg.error(format!("Unexpected argument: `{arg}`, expected a column")));
    };
    parse_columns(model, &name, position, width)
}

fn complete_arg(
    model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    _index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let typed = match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => a.text.as_str(),
        // A field name or a group's id being typed: `group f(co`.
        Some(ParsedArgKind::Call(name, args)) => {
            return super::complete_field_call(model, name, args).into();
        }
        None => "",
        _ => return Completion::None,
    };

    // No sign is read in front of a column here.
    column_candidates(typed)
        .into_iter()
        .filter(|c| !c.starts_with(['+', '-']))
        .collect::<Vec<_>>()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::cmds::{exec, exec_args, grouped_model},
        session::Blind,
    };

    /// The columns a line leaves the events grouped by.
    fn grouped(args: &str) -> Vec<Column> {
        let state = exec_args(&Command::group(), args)
            .unwrap_or_else(|e| panic!("`group {args}` failed: {e}"))
            .state;
        let ViewMode::Grouped(columns) = state.view else {
            panic!("`group {args}` did not group");
        };
        columns
    }

    #[test]
    fn group_sets_the_column_the_line_names() {
        assert_eq!(grouped("level"), vec![Column::Level]);
        // A field is a column like any other, and is named by a call.
        assert_eq!(
            grouped("field(count)"),
            vec![Column::Field("count".to_owned())]
        );
    }

    #[test]
    fn group_sets_every_column_the_line_names_in_order() {
        // A group's fields are added where it is named.
        let mut session = crate::cmd::cmds::session();
        session.model = grouped_model();
        exec(&mut session, &Command::group(), "level g(foo.2) target").unwrap();
        assert_eq!(
            session.state.view,
            ViewMode::Grouped(vec![
                Column::Level,
                Column::Field("a".to_owned()),
                Column::Field("y".to_owned()),
                Column::Target,
            ])
        );
    }

    #[test]
    fn a_column_named_twice_is_an_error_but_a_field_a_group_names_again_is_not() {
        let Err(error) = exec_args(&Command::group(), "level time lev") else {
            panic!("`level` is named twice");
        };
        assert_eq!(error.message(), "Duplicate column: `level`");

        let mut session = crate::cmd::cmds::session();
        session.model = grouped_model();
        exec(&mut session, &Command::group(), "field(y) g(foo.2)").unwrap();
        assert_eq!(
            session.state.view,
            ViewMode::Grouped(vec![
                Column::Field("y".to_owned()),
                Column::Field("a".to_owned()),
            ])
        );
    }

    #[test]
    fn group_on_its_own_drops_the_grouping() {
        let mut session = exec_args(&Command::group(), "level").unwrap();
        exec(&mut session, &Command::group(), "").unwrap();
        assert_eq!(session.state.view, ViewMode::Events);
    }

    #[test]
    fn dropping_a_grouping_which_is_not_there_leaves_the_spans_view_alone() {
        let mut session = crate::cmd::cmds::session();
        for line in ["group", "reset group"] {
            session.state.view = ViewMode::Spans;
            session.handle_input(line, &Blind::default());
            assert_eq!(session.state.view, ViewMode::Spans, "`{line}`");
        }
    }

    #[test]
    fn a_group_of_events_is_grouped_by_its_fields() {
        // Read into its fields as the line runs, as `columns` and `sort` read
        // one, and by a prefix of the call as they do.
        let mut session = crate::cmd::cmds::session();
        session.model = grouped_model();
        exec(&mut session, &Command::group(), "g(foo.2)").unwrap();
        assert_eq!(
            session.state.view,
            ViewMode::Grouped(vec![
                Column::Field("a".to_owned()),
                Column::Field("y".to_owned())
            ])
        );

        session.handle_input("show group", &Blind::default());
        assert_eq!(
            session.view_state.status.message(),
            "Grouped by: field(a), field(y)"
        );
        assert_eq!(session.state.summary(), "Grouped by: field(a), field(y)");
    }

    #[test]
    fn a_group_no_events_are_in_is_an_error() {
        assert!(exec_args(&Command::group(), "group(nonesuch)").is_err());
    }

    #[test]
    fn a_column_is_named_by_a_prefix() {
        assert_eq!(grouped("lev"), vec![Column::Level]);
        assert_eq!(grouped("f(count)"), vec![Column::Field("count".to_owned())]);
        // The whole of one name, though `thread_name` and `thread_id` start
        // with it too.
        assert_eq!(grouped("thread"), vec![Column::Thread]);
    }

    #[test]
    fn a_prefix_of_several_columns_is_ambiguous() {
        let Err(UserError::InputError(error)) = exec_args(&Command::group(), "thread_") else {
            panic!("`thread_` named one column");
        };
        assert_eq!(error.message(), "`thread_` is ambiguous");
        assert_eq!(
            error.suggestion_line().unwrap(),
            "- could be any of: thread_name, thread_id"
        );
    }

    #[test]
    fn anything_but_columns_is_an_error() {
        for args in ["nonesuch", "level nonesuch", "(level)", "-level", "t"] {
            assert!(
                exec_args(&Command::group(), args).is_err(),
                "`group {args}`"
            );
        }
    }

    #[test]
    fn show_and_reset_read_the_grouping() {
        let mut session = exec_args(&Command::group(), "level").unwrap();
        session.handle_input("show group", &Blind::default());
        assert_eq!(session.view_state.status.message(), "Grouped by: level");

        session.handle_input("reset group", &Blind::default());
        assert_eq!(session.state.view, ViewMode::Events);
        session.handle_input("show group", &Blind::default());
        assert_eq!(session.view_state.status.message(), "Ungrouped");
    }

    #[test]
    fn group_is_a_frame_in_the_history() {
        let mut session = crate::cmd::cmds::session();
        session.handle_input("group level", &Blind::default());
        assert_eq!(session.history().entry_count(), 1);

        session.history_prev(&Blind::default());
        assert_eq!(session.state.view, ViewMode::Spans);
    }

    #[test]
    fn the_grouping_is_in_the_summary() {
        let mut session = exec_args(&Command::group(), "level").unwrap();
        assert_eq!(session.state.summary(), "Grouped by: level");

        // After what narrows the table, which the summary leads with.
        exec(&mut session, &Command::search(), "x").unwrap();
        assert_eq!(session.state.summary(), r#"Search: "x"; group: level"#);
    }

    #[test]
    fn completion_offers_columns_and_calls_without_a_sign() {
        let completion = complete_arg(&Model::new(), &InputSource::None, &[], 0, None);
        let offered = completion.suggestions();
        assert!(offered.contains(&"level ".to_owned()));
        assert!(offered.contains(&"field(".to_owned()));
        assert!(offered.contains(&"group(".to_owned()));
        // A sign is what `sort` reads, and `group` turns away.
        assert!(!offered.iter().any(|c| c.starts_with(['+', '-'])));
    }
}
