use crate::{
    UserError,
    cmd::{
        Command,
        args::ParsedArg,
        cmds::{ALL, COMMANDS, StateOf, complete_command_name, scroll_page, state_of},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, History, KeyPress, Session, SidebarController, State, View},
};

impl Command {
    pub const fn show() -> Self {
        Command {
            name: "show",
            aliases: &[],
            help: "Show the state a command has set.

COMMAND: the command whose state to show.

With a command, shows its state in the status bar: the displayed columns for `columns`, the filter for `filter`, and so on. With no argument, or `all`, opens a side bar showing the state of every command which has any.
",
            signature: "show [COMMAND | all]?",
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: show,
            complete_arg,
        }
    }
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    complete_command_name(index, arg, &[ALL])
}

fn show(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let of = match args.as_slice() {
        [] => StateOf::All,
        [arg] => state_of(arg)?,
        [_, arg, ..] => return Err(arg.error(format!("Unexpected argument: {arg}"))),
    };

    let status = &mut session.view_state.status;
    match of {
        StateOf::All => session.view_state.show_sidebar(Box::new(StateSidebar {
            text: String::new(),
        })),
        StateOf::Command(command) => match command.state() {
            Some(state) => status.set_shown((state.show)(&session.state)),
            None => status.set_message(format!("`{}` has no state to show", command.name)),
        },
    }

    Ok(())
}

/// Every command's state, one to a line, in the order the help lists the
/// commands.
fn state_text(state: &State) -> String {
    COMMANDS
        .iter()
        .filter_map(|c| c.state().map(|s| (s.show)(state)))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The side bar `show` opens: the state of every command which has any.
///
/// Worked out again on every refresh rather than once as it opens, so that it
/// keeps up with the lines run while it is open -- which is what it is most
/// likely open to watch.
struct StateSidebar {
    text: String,
}

impl SidebarController for StateSidebar {
    /// Drawn from the state on the screen: in the middle of a walk through
    /// the history, that is the state the next line runs from.
    fn refresh(
        &mut self,
        _model: &Model,
        _history: &History,
        _newest: &State,
        shown: &State,
        _view: &dyn View,
    ) {
        self.text = state_text(shown);
    }

    fn command(&self) -> &'static str {
        "show"
    }

    fn title(&self) -> String {
        "show all".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
        scroll_page(key, view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Error,
        cmd::{
            Column,
            args::parse_args,
            cmds::{exec, exec_args, session},
            predicate::Predicate,
        },
        session::{Order, ViewState},
    };

    /// A view which draws nothing, for running whole lines.
    struct Blind;

    impl View for Blind {
        fn invalidate(&self, _state: &ViewState) {}

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }
    }

    /// A state with every command's part of it moved away from the default.
    fn state() -> State {
        State {
            columns: vec![Column::Message, Column::Level],
            sort: vec![
                (Column::Level, Order::Descending),
                (Column::Span, Order::Ascending),
            ],
            filter: Some(Predicate::parse(&parse_args("level >= warn").unwrap()).unwrap()),
            sort_filters: vec![Column::Span],
            search: Some("it's".to_owned()),
        }
    }

    /// What `show` puts in the status bar, run over [`state`].
    fn shown(args: &str) -> String {
        let mut session = session();
        session.state = state();
        exec(&mut session, &Command::show(), args)
            .unwrap_or_else(|e| panic!("`show {args}` failed: {e}"));
        session.view_state.status.message()
    }

    #[test]
    fn show_says_what_a_command_has_set() {
        assert_eq!(shown("columns"), "Columns: message, level");
        assert_eq!(shown("filter"), r#"Filter: level >= "warn""#);
        // A `!` column is `sort`'s, and is written the way `sort` reads it.
        assert_eq!(shown("sort"), "Sort order: -level, span!");
        // Quoted, since the term is text which could hold anything.
        assert_eq!(shown("search"), r#"Search: "it's""#);
    }

    #[test]
    fn show_finds_its_command_as_a_line_does() {
        // By a prefix and by an alias, since the argument is a command's name
        // however the user would type it as one.
        assert_eq!(shown("col"), "Columns: message, level");
        assert_eq!(shown("cols"), "Columns: message, level");
        assert_eq!(shown("fil"), r#"Filter: level >= "warn""#);
    }

    #[test]
    fn show_says_when_a_part_of_the_state_is_empty() {
        // Nothing at all would read as the command having broken.
        let session = exec_args(&Command::show(), "filter").unwrap();
        assert_eq!(session.view_state.status.message(), "Filter: none");
        let session = exec_args(&Command::show(), "search").unwrap();
        assert_eq!(session.view_state.status.message(), "Search: none");
    }

    #[test]
    fn a_command_with_no_state_is_said_to_have_none() {
        // Not an error: the name is a command, and the answer is that there
        // is nothing to show for it.
        assert_eq!(shown("help"), "`help` has no state to show");
        assert_eq!(shown("targets"), "`targets` has no state to show");
    }

    #[test]
    fn what_show_says_is_marked_to_be_cut_short() {
        // It can be as long as a filter, so the bar cuts it rather than
        // clipping it, and says where the rest of it is.
        let session = exec_args(&Command::show(), "columns").unwrap();
        assert!(session.view_state.status.message_continued().is_some());
        let session = exec_args(&Command::show(), "help").unwrap();
        assert_eq!(session.view_state.status.message_continued(), None);
    }

    #[test]
    fn show_with_nothing_or_all_opens_the_state_side_bar() {
        for args in ["", "all"] {
            let session = exec_args(&Command::show(), args).unwrap();
            let side_bar = session.view_state.side_bar.expect("the side bar it opens");
            assert_eq!(side_bar.title(), "show all", "`show {args}`");
        }
    }

    #[test]
    fn the_side_bar_lists_every_command_with_state() {
        assert_eq!(
            state_text(&state()),
            "Filter: level >= \"warn\"\n\
             Search: \"it's\"\n\
             Sort order: -level, span!\n\
             Columns: message, level"
        );
    }

    #[test]
    fn the_side_bar_keeps_up_with_the_lines_run_while_it_is_open() {
        let mut session = session();
        session.handle_input("show", &Blind);
        session.handle_input("filter level", &Blind);
        let text = session.view_state.side_bar.as_ref().unwrap().display();
        assert!(text.contains("Filter: level"), "{text}");
    }

    #[test]
    fn show_is_not_a_frame_in_the_history() {
        // It changes nothing on the screen, so there is nothing to walk back
        // to -- and a walk has to stay where it is while the user looks.
        let mut session = session();
        session.handle_input("show columns", &Blind);
        session.handle_input("show", &Blind);
        assert_eq!(session.history().entry_count(), 0);
    }

    #[test]
    fn a_word_which_names_no_command_is_pointed_at() {
        // Where it was typed in the line, past the command word.
        let Err(error) = exec_args(&Command::show(), " zzz") else {
            panic!("`zzz` names no command");
        };
        let crate::UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        assert_eq!(e.span(), (1, 3));
        assert_eq!(error.message(), "no command matches `zzz`");
    }

    #[test]
    fn show_takes_one_command() {
        assert!(exec_args(&Command::show(), "columns filter").is_err());
        assert!(exec_args(&Command::show(), "(columns)").is_err());
    }

    #[test]
    fn the_argument_completes_to_a_command_or_all() {
        let args = parse_args("a").unwrap();
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, 0, args.first()).suggestions(),
            ["all "]
        );
        let args = parse_args("fil").unwrap();
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, 0, args.first()).suggestions(),
            ["filter "]
        );
    }
}
