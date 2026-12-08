use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::ParsedArg,
        cmds::{ALL, StateOf, complete_command_name, state_of},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, State},
};

impl Command {
    pub const fn reset() -> Self {
        Command {
            name: "reset",
            aliases: &[],
            help: "Reset a command's state.

`COMMAND`: the command whose state to reset, or `all` to reset every command's state.

Input history is not reset. To reset history, use `clear`.
",
            signature: "reset [COMMAND | all]",
            historic: true,
            state: None,
            shorthand: Shorthand::None,
            exec: reset,
            complete_arg,
        }
    }
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    complete_command_name(index, arg, &[ALL])
}

fn reset(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let of = match args.as_slice() {
        // Unlike `show`, which only looks: resetting everything is a line
        // worth having to spell out.
        [] => {
            return Err(UserError::Other(format!(
                "Expected a command to reset, or `{ALL}`"
            )));
        }
        [arg] => state_of(arg)?,
        [_, arg, ..] => return Err(arg.error(format!("Unexpected argument: {arg}"))),
    };

    match of {
        StateOf::All => {
            // The whole of the state rather than each command's part of it in
            // turn: the two are the same -- a test below keeps them so -- and
            // this cannot miss a part no command has claimed.
            session.state = State::default();
            session.view_state.hide_sidebar();
            session
                .view_state
                .status
                .set_message("Reset everything".to_owned());
        }
        StateOf::Command(command) => {
            // Whether or not it has state: a side bar is the part of a
            // command which is on the screen, and `reset navigate` is a way to
            // be rid of it.
            session.view_state.close_sidebar_of(command.name);
            let status = &mut session.view_state.status;
            match command.state() {
                Some(state) => {
                    (state.reset)(&mut session.state);
                    status.set_message(format!("Reset `{}`", command.name));
                }
                None => status.set_message(format!("`{}` has no state to reset", command.name)),
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::session::Blind;
    use crate::{
        cmd::{
            Column,
            args::parse_args,
            cmds::{COMMANDS, exec, exec_args, session},
            predicate::Predicate,
        },
        session::{Order, ViewMode},
    };

    /// A state with every command's part of it moved away from the default.
    fn state() -> State {
        State {
            columns: vec![Column::Message, Column::Level],
            sort: vec![(Column::Level, Order::Descending)],
            filter: Some(
                Predicate::parse(&parse_args("level >= warn").unwrap(), &Model::new()).unwrap(),
            ),
            sort_filters: vec![Column::Level],
            search: Some("warn".to_owned()),
            search_context: 0,
            highlight: Some("fail".to_owned()),
            view: ViewMode::Spans,
            histogram: true,
            squash: crate::session::Squash {
                events: true,
                spans: true,
                unsquashed: Vec::new(),
            },
            equivalences: Default::default(),
        }
    }

    /// [`state`] with `reset` run over it.
    fn reset(args: &str) -> Session {
        let mut session = session();
        session.state = state();
        exec(&mut session, &Command::reset(), args)
            .unwrap_or_else(|e| panic!("`reset {args}` failed: {e}"));
        session
    }

    #[test]
    fn reset_puts_back_one_command_s_state_and_leaves_the_rest() {
        let (default, before) = (State::default(), state());

        let after = reset("columns").state;
        assert_eq!(after.columns, default.columns);
        assert_eq!(after.filter, before.filter);
        assert_eq!(after.search, before.search);

        let after = reset("filter").state;
        assert_eq!(after.filter, None);
        assert_eq!(after.columns, before.columns);

        let after = reset("search").state;
        assert_eq!(after.search, None);
        assert_eq!(after.filter, before.filter);
    }

    #[test]
    fn a_sort_s_required_columns_go_with_it_and_not_with_the_filter() {
        // They narrow the table the way the filter does, but a `sort` line
        // asked for them.
        let after = reset("sort").state;
        assert_eq!(after.sort, State::default().sort);
        assert_eq!(after.sort_filters, []);
        assert!(after.filter.is_some());

        let after = reset("filter").state;
        assert_eq!(after.sort_filters, [Column::Level]);
    }

    #[test]
    fn reset_says_which_command_it_reset() {
        // Under the command's own name, however it was typed.
        let session = reset("fil");
        assert_eq!(session.view_state.status.message(), "Reset `filter`");
    }

    #[test]
    fn reset_all_puts_back_the_whole_state() {
        let after = reset("all").state;
        assert_eq!(after, State::default());
    }

    #[test]
    fn every_part_of_the_state_belongs_to_a_command() {
        // `reset all` resets the whole state at once; resetting each command
        // in turn has to come to the same thing, or a part of the state would
        // be one which no command can show or reset on its own.
        let mut state = state();
        for command in &COMMANDS {
            if let Some(s) = command.state() {
                (s.reset)(&mut state);
            }
        }
        assert_eq!(state, State::default());
    }

    #[test]
    fn a_command_with_no_state_is_said_to_have_none() {
        let session = reset("help");
        assert_eq!(
            session.view_state.status.message(),
            "`help` has no state to reset"
        );
        assert_eq!(session.state, state());
    }

    #[test]
    fn reset_closes_the_side_bar_of_the_command_it_names() {
        // Even though `navigate` has no state of its own: the side bar is the
        // part of it on the screen.
        let mut session = session();
        session.handle_input("navigate targets", &Blind::default());
        assert!(session.has_sidebar());
        session.handle_input("reset navigate", &Blind::default());
        assert!(!session.has_sidebar());
        assert_eq!(
            session.view_state.status.message(),
            "`navigate` has no state to reset"
        );
    }

    #[test]
    fn reset_leaves_another_command_s_side_bar_open() {
        let mut session = session();
        session.handle_input("history", &Blind::default());
        session.handle_input("reset filter", &Blind::default());
        assert!(session.has_sidebar());
        // `show`'s own side bar is closed by resetting `show`, which has no
        // state either.
        session.handle_input("show", &Blind::default());
        session.handle_input("reset show", &Blind::default());
        assert!(!session.has_sidebar());
    }

    #[test]
    fn reset_all_closes_any_side_bar() {
        let mut session = session();
        session.handle_input("help", &Blind::default());
        session.handle_input("reset all", &Blind::default());
        assert!(!session.has_sidebar());
    }

    #[test]
    fn a_reset_which_fails_leaves_the_side_bar_open() {
        let mut session = session();
        session.handle_input("navigate targets", &Blind::default());
        session.handle_input("reset navigate extra", &Blind::default());
        assert!(session.has_sidebar());
    }

    #[test]
    fn reset_is_a_frame_in_the_history_and_keeps_the_ones_before_it() {
        // It changes what is shown, so it can be walked back through -- and
        // unlike `clear`, the frames before it stay.
        let mut session = session();
        session.handle_input("filter level", &Blind::default());
        session.handle_input("reset filter", &Blind::default());
        assert_eq!(session.history().entry_count(), 2);

        session.history_prev(&Blind::default());
        assert!(session.state.filter.is_some());
    }

    #[test]
    fn reset_leaves_the_input_alone_and_is_saved() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let input = InputSource::Files(vec![Path::new("a.log").to_owned()]);
        let mut session = Session::new(input.clone(), Model::new(), Some(path.clone()));
        session.handle_input("filter level", &Blind::default());
        session.handle_input("reset all", &Blind::default());

        assert_eq!(session.input(), &input);
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("reset all"), "{saved}");
    }

    #[test]
    fn reset_needs_something_to_reset() {
        let Err(error) = exec_args(&Command::reset(), "") else {
            panic!("`reset` on its own resets nothing");
        };
        assert_eq!(error.message(), "Expected a command to reset, or `all`");
        assert!(exec_args(&Command::reset(), "zzz").is_err());
        assert!(exec_args(&Command::reset(), "columns filter").is_err());
    }
}
