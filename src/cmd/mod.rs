use std::sync::LazyLock;

use crate::{
    cmd::args::ParsedArg,
    model::Column,
    session::{Session, SidebarController, State, View, ViewState},
};

mod args;

pub struct Dispatcher {}

impl Dispatcher {
    /// Find the one command a parsed line names, by its name or an alias.
    ///
    /// Matching on a prefix means a short word can name more than one command;
    /// which ones is what the user has to know to type more, so the error
    /// lists them rather than counting them.
    pub fn lookup(&self, cmd: &str) -> Result<CmdFn, String> {
        lookup_cmd(cmd).map(|c| c.exec)
    }
}

fn lookup_cmd(cmd: &str) -> Result<&Command, String> {
    let matched: Vec<_> = COMMANDS.iter().filter(|c| c.matches(cmd)).collect();
    match matched.as_slice() {
        [command] => Ok(command),
        [] => Err(format!("no command matches `{}`", cmd)),
        _ => {
            let names: Vec<_> = matched.iter().map(|c| c.name).collect();
            Err(format!("`{}` could be any of: {}", cmd, names.join(", ")))
        }
    }
}

/// Read a typed line as a command, or `None` when there is no command in it.
///
/// A blank line is not a mistake to report -- pressing enter at an empty
/// prompt is how a user looks at what is already on the screen -- so it comes
/// back as `None` rather than as an error.
pub fn parse(input: &str) -> Result<Option<ParsedCmd>, Vec<String>> {
    let input = input.trim();
    match input.split_whitespace().next() {
        Some(s) => Ok(Some(ParsedCmd {
            name: s.to_owned(),
            args: args::parse_args(&input[s.len()..]).map_err(|s| vec![s])?,
        })),
        None => Ok(None),
    }
}

pub struct ParsedCmd {
    pub name: String,
    pub args: Vec<ParsedArg>,
}

pub type CmdFn =
    &'static dyn Fn(State, ViewState, Vec<ParsedArg>) -> Result<(State, ViewState), String>;

struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    aliases: &'static [&'static str],
    help: &'static str,
    signature: &'static str,
    exec: CmdFn,
}

const COMMANDS: [Command; 3] = [Command::help(), Command::exit(), Command::columns()];

impl Command {
    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    fn matches(&self, typed: &str) -> bool {
        self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
    }

    const fn help() -> Self {
        fn show_help(
            state: State,
            mut view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            let sidebar = match args.first() {
                Some(ParsedArg::Atom(n)) => {
                    let Ok(cmd) = lookup_cmd(n) else {
                        return Err(format!("Unknown command: {n}"));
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
                    return Err(format!("Expected command name: found {a}"));
                }
                None => HelpSidebar::new(),
            };
            view.show_sidebar(Box::new(sidebar));

            Ok((state, view))
        }

        Command {
            name: "help",
            aliases: &[],
            help: "Display this help message, or detailed help for any command.

COMMAND: a command to provide detailed help for",
            signature: "help [COMMAND]",
            exec: &show_help,
        }
    }

    const fn exit() -> Self {
        fn exit(
            state: State,
            mut view: ViewState,
            _args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            view.terminate = true;

            Ok((state, view))
        }

        Command {
            name: "exit",
            aliases: &["quit"],
            help: "Exit Sawmill (ctrl + c).",
            signature: "exit",
            exec: &exit,
        }
    }

    const fn columns() -> Self {
        fn columns(
            mut state: State,
            mut view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            match args.first() {
                None => {
                    let mut text = "Currently displayed columns: ".to_owned();
                    for (i, a) in state.columns.iter().enumerate() {
                        if i != 0 {
                            text.push_str(", ");
                        }
                        text.push_str(&a.to_string());
                    }
                    text.push('.');
                    view.status.set_message(text);
                }
                Some(arg) => match arg {
                    ParsedArg::Atom(arg) => match arg.chars().next() {
                        Some('+') => {
                            let col: Column = arg[1..].parse()?;
                            if !state.columns.contains(&col) {
                                state.columns.push(col);
                            } else {
                                return Err(format!("Column already displayed: {col}"));
                            }
                        }
                        Some('-') => {
                            let col: Column = arg[1..].parse()?;
                            if !state.columns.contains(&col) {
                                return Err(format!("Column not displayed: {col}"));
                            } else {
                                state.columns.retain(|c| *c != col);
                            }
                        }
                        _ => {
                            return Err(format!(
                                "Unexpected argument: {arg}, expected one of `+COL`, `-COL`, `(COL,*)`"
                            ));
                        }
                    },
                    ParsedArg::Group(cols) => {
                        let cols = cols
                            .iter()
                            .map(|a| {
                                let ParsedArg::Atom(a) = a else {
                                    return Err(format!("Unexpected argument: {a}"));
                                };
                                a.parse()
                            })
                            .collect::<Result<Vec<Column>, String>>()?;
                        state.columns = cols;
                    }
                    p @ ParsedArg::Pair(_, _) => return Err(format!("Unexpected argument: {p}")),
                },
            }
            Ok((state, view))
        }

        Command {
            name: "columns",
            aliases: &[],
            help: "Manage the columns displayed in tables of events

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
",
            signature: "columns [+COL | -COL | (COL,*)]",
            exec: &columns,
        }
    }
}

/// The help text, rendered by the first side bar to ask for it and kept for
/// the rest of the run.
static HELP_TEXT: LazyLock<String> = LazyLock::new(HelpSidebar::render);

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

    fn render() -> String {
        let mut result = "Commands:\n\n".to_owned();
        for c in &COMMANDS {
            result.push('`');
            result.push_str(c.name);
            result.push('`');
            if let Some(summary) = c.help.lines().next() {
                result.push_str(": ");
                result.push_str(summary);
            }
            result.push('\n');
        }

        result
    }
}

impl SidebarController for HelpSidebar {
    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn on_press(&mut self, _c: char, _session: &mut Session, _view: &dyn View) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::NoInput;

    /// Run a command against the state of a session which has read nothing,
    /// as the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&NoInput, crate::display::Data::None);
        (command.exec)(State::default(), view_state, Vec::new()).unwrap()
    }

    #[test]
    fn every_command_has_a_distinct_name() {
        // The name is how a typed line finds its command, so two commands
        // sharing one would make the second unreachable.
        for (i, command) in COMMANDS.iter().enumerate() {
            assert!(!command.name.is_empty());
            assert!(!COMMANDS[..i].iter().any(|c| c.name == command.name));
        }
    }

    #[test]
    fn no_alias_collides_with_a_name_or_another_alias() {
        // An alias is matched exactly as a name is, so one shared by two
        // commands is ambiguous however much of it is typed -- the dispatcher
        // would reject it rather than pick one.
        let names = || {
            COMMANDS
                .iter()
                .flat_map(|c| [c.name].into_iter().chain(c.aliases.iter().copied()))
        };
        for (i, name) in names().enumerate() {
            assert!(!name.is_empty());
            assert!(
                !names().take(i).any(|n| n == name),
                "duplicate name `{name}`"
            );
        }
    }

    #[test]
    fn a_command_is_found_by_an_alias_as_well_as_by_its_name() {
        // `q` is a prefix of no command name at all; it only reaches `exit`
        // through the alias.
        for typed in ["exit", "e", "quit", "q"] {
            let exec = Dispatcher {}.lookup(typed).unwrap();
            let view_state = ViewState::new(&NoInput, crate::display::Data::None);
            let (_, view) = exec(State::default(), view_state, Vec::new()).unwrap();
            assert!(view.terminate, "`{typed}` did not reach exit");
        }
    }

    #[test]
    fn a_line_with_no_command_in_it_parses_as_nothing() {
        // Enter at an empty prompt, or on a line of spaces: there is nothing
        // to run, and nothing the user did wrong.
        for typed in ["", "   ", "\t "] {
            assert!(parse(typed).unwrap().is_none(), "{typed:?}");
        }
    }

    #[test]
    fn a_word_which_names_no_command_is_reported_with_the_word() {
        // A command is a function, which is not `Debug`, so the error comes
        // out by pattern rather than through `unwrap_err`.
        let Err(error) = Dispatcher {}.lookup("zzz") else {
            panic!("`zzz` names no command");
        };
        assert_eq!(error, "no command matches `zzz`");
    }

    #[test]
    fn a_word_which_names_several_commands_lists_them() {
        // The empty name is a prefix of every command, which is the only way
        // to be ambiguous while no two commands share a prefix. It cannot be
        // typed -- `parse` gives back nothing for a blank line -- so the
        // command is built here rather than parsed.
        let Err(error) = Dispatcher {}.lookup("") else {
            panic!("the empty name matches every command");
        };
        for command in &COMMANDS {
            assert!(error.contains(command.name), "{error}");
        }
    }

    #[test]
    fn exit_asks_the_session_to_terminate() {
        let (_, view) = exec(&Command::exit());
        assert!(view.terminate);
    }

    #[test]
    fn a_command_leaves_the_rest_of_the_view_state_alone() {
        // `show_sidebar` takes the state by value and gives it back, so a
        // command which only means to show a side bar must not drop anything
        // else on the way through.
        let (_, view) = exec(&Command::help());
        assert!(!view.terminate);
    }
}
