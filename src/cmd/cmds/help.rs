use std::sync::LazyLock;

use crate::{
    UserError,
    cmd::{
        Command,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::COMMANDS,
        lookup_cmd,
    },
    session::{
        Completion, Key, KeyPress, Session, SidebarController, SidebarScroll, State, View,
        ViewState,
    },
};

impl Command {
    pub const fn help() -> Self {
        Command {
            name: "help",
            aliases: &["h"],
            help: "Display this help message, or detailed help for any command.

COMMAND: a command to provide detailed help for",
            signature: "help [COMMAND]",
            historic: false,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &show_help,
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
        None => "",
        _ => return Completion::None,
    };

    // A finished name is followed by a space: the word is done, and whatever
    // the user types next is the next thing rather than more of it.
    //
    // The words come from the commands themselves, so a word which starts both
    // a name and one of that command's aliases is offered once, as the name --
    // the argument names a command, and both spellings reach the same one.
    Completion::Suggestions(
        COMMANDS
            .iter()
            .flat_map(|c| c.completion_names(arg))
            .map(|c| format!("{c} "))
            .collect(),
    )
}

fn show_help(
    state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    let sidebar = match args.first() {
        Some(
            arg @ ParsedArg {
                kind: ParsedArgKind::Atom(Atom { text: n, .. }),
                ..
            },
        ) => {
            let Ok(cmd) = lookup_cmd(n) else {
                return Err(arg.error(format!("Unknown command: {n}")));
            };
            let mut text = format!("`{}`:\n\n> ", cmd.name);
            text.push_str(&cmd.signature);
            text.push_str("\n\n");
            text.push_str(&cmd.help);
            if !cmd.aliases.is_empty() {
                text.push_str("\n\nAliases:\n");
                for a in cmd.aliases {
                    text.push_str("  - `");
                    text.push_str(a);
                    text.push_str("`\n");
                }
            }
            HelpSidebar::with_text(text)
        }
        Some(a) => {
            return Err(a.error(format!("Expected command name: found {a}")));
        }
        None => HelpSidebar::new(),
    };
    view.show_sidebar(Box::new(sidebar));

    Ok((state, view))
}

/// The help text, rendered by the first side bar to ask for it and kept for
/// the rest of the run.
static HELP_TEXT: LazyLock<String> = LazyLock::new(help_msg);

pub struct HelpSidebar {
    text: String,
}

impl HelpSidebar {
    pub fn new() -> Self {
        HelpSidebar {
            text: HELP_TEXT.clone(),
        }
    }

    fn with_text(text: String) -> Self {
        HelpSidebar { text }
    }
}

impl SidebarController for HelpSidebar {
    /// The help is a page to read while the next command is typed, so it does
    /// not take the keys away from the command input -- most often it is being
    /// read to find out what to type. The scroll keys reach it after a
    /// ctrl-tab, which is what the help text itself says.
    fn takes_focus(&self) -> bool {
        false
    }

    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    /// The help text is a page to read, so the keys which move it are the ones
    /// which move any page. How far each of them really moves it is the view's
    /// to say: only the view knows how much of the text is on the screen.
    fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
        let by = match key.key {
            Key::Up => SidebarScroll::Up,
            Key::Down => SidebarScroll::Down,
            Key::PageUp => SidebarScroll::PageUp,
            Key::PageDown => SidebarScroll::PageDown,
            // Everything else is nothing to do with reading help: the keys
            // which run commands are the command input's, and the user is one
            // esc away from them.
            _ => return,
        };
        view.scroll_sidebar(by);
    }
}

fn help_msg() -> String {
    let mut result = "Use `ctrl + tab` to cycle focus between panels.\n\nUse `tab` for autocomplete.\n\nUse `shift` + `up`/`down` to browse history.\n\nCommands:\n\n".to_owned();
    for (c, line_break) in COMMANDS.iter().zip(&super::CMD_HELP_BREAKS) {
        result.push('`');
        result.push_str(c.name);
        result.push('`');
        if let Some(summary) = c.help.lines().next() {
            for _ in 0..10usize.saturating_sub(c.name.len()) {
                result.push(' ');
            }
            result.push_str(summary);
        }
        if *line_break {
            result.push('\n');
        }
        result.push('\n');
    }

    result
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{Error, data::display::Data, data::model::Model, input::InputSource};

    /// A view which records what the side bar asks it to scroll, so that a
    /// controller can be pressed without a terminal.
    #[derive(Default)]
    struct Recorder(RefCell<Vec<SidebarScroll>>);

    impl View for Recorder {
        fn invalidate(&self, _state: &ViewState) {}

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn scroll_sidebar(&self, by: SidebarScroll) {
            self.0.borrow_mut().push(by);
        }
    }

    /// Press a key on a help side bar, and give back what it asked the view
    /// for.
    fn press(key: Key) -> Vec<SidebarScroll> {
        let mut session = Session::new(InputSource::None, Model::new());
        let view = Recorder::default();
        HelpSidebar::new().on_press(
            KeyPress {
                key,
                ctrl: false,
                shift: false,
            },
            &mut session,
            &view,
        );

        view.0.into_inner()
    }

    /// Run a command against the state of a session which has read nothing, as
    /// the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        (command.exec)(State::default(), view_state, Vec::new()).unwrap()
    }

    #[test]
    fn a_word_which_names_no_command_is_pointed_at() {
        // `help` is handed the name as an argument rather than as the command
        // word, so the position is the argument's own.
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        let args = crate::cmd::args::parse_args("zzz").unwrap();
        let Err(error) = show_help(State::default(), view_state, args) else {
            panic!("`zzz` names no command");
        };
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        assert_eq!(e.span(), (0, 3));
        assert_eq!(error.message(), "Unknown command: zzz");
    }

    #[test]
    fn an_argument_completes_to_an_alias_as_well_as_to_a_name() {
        // `help` is given either, so both are words the argument could
        // become, and a word which starts an alias is finished as that alias
        // rather than as the name it reaches.
        let args = crate::cmd::args::parse_args("q").unwrap();
        assert_eq!(complete_arg(0, args.first()).suggestions(), ["quit "]);
        let args = crate::cmd::args::parse_args("e").unwrap();
        assert_eq!(complete_arg(0, args.first()).suggestions(), ["exit "]);
        // A word which starts both a name and that command's own alias is
        // offered once, as the name: `col` reaches `columns` whichever
        // spelling it is finished as, so two candidates would be a choice
        // between nothing.
        let args = crate::cmd::args::parse_args("col").unwrap();
        assert_eq!(complete_arg(0, args.first()).suggestions(), ["columns "]);
        // Every command when there is nothing to narrow them down, which is
        // the list `help ` on its own offers -- each under its name, by the
        // same rule: the empty word starts every alias as well.
        let all = complete_arg(0, None);
        let all = all.suggestions();
        assert_eq!(all.len(), COMMANDS.len(), "{all:?}");
        assert!(all.contains(&"exit ".to_owned()), "{all:?}");
        assert!(all.contains(&"columns ".to_owned()), "{all:?}");
        // Only the first argument is completed: `help` takes one command,
        // and nothing to offer is `None` rather than an empty list.
        assert_eq!(complete_arg(1, None), Completion::None);
    }

    #[test]
    fn the_keys_which_move_a_page_move_the_help_text() {
        assert_eq!(press(Key::Up), [SidebarScroll::Up]);
        assert_eq!(press(Key::Down), [SidebarScroll::Down]);
        assert_eq!(press(Key::PageUp), [SidebarScroll::PageUp]);
        assert_eq!(press(Key::PageDown), [SidebarScroll::PageDown]);
    }

    #[test]
    fn any_other_key_does_nothing_to_the_help_text() {
        // Typing is the command input's, not the help's: a letter pressed here
        // is neither scrolled by nor swallowed into the side bar.
        assert_eq!(press(Key::Char('j')), []);
        assert_eq!(press(Key::Enter), []);
        assert_eq!(press(Key::Home), []);
    }

    #[test]
    fn a_command_leaves_the_rest_of_the_view_state_alone() {
        // `show_sidebar` takes the state by value and gives it back, so a
        // command which only means to show a side bar must not drop anything
        // else on the way through.
        let (_, view) = exec(&Command::help());
        assert!(!view.terminate);
    }

    #[test]
    fn the_help_side_bar_leaves_the_keys_with_the_command_input() {
        // It is most often open to find out what to type next, so taking the
        // keys would put an esc between reading the help and using it.
        let (_, view) = exec(&Command::help());
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert!(!sidebar.takes_focus());
    }
}
