use crate::session::{Session, SidebarController, State, View, ViewState};

pub struct Dispatcher {}

impl Dispatcher {
    pub fn dispatch(&self, cmd: ParsedCmd) -> Result<CmdFn, String> {
        let matched: Vec<_> = COMMANDS.iter().filter(|c| c.matches(&cmd.name)).collect();
        if matched.len() != 1 {
            // todo better error message
            return Err(format!("{} possible matching commands", matched.len()));
        }
        let matched = matched[0];
        // todo args
        Ok(matched.exec)
    }
}

pub fn parse(input: &str) -> Result<ParsedCmd, Vec<String>> {
    let input = input.trim();
    match input.split_whitespace().next() {
        // todo args, shortcut names
        Some(s) => Ok(ParsedCmd {
            name: s.to_owned(),
            args: Vec::new(),
        }),
        // todo handle empty lines without error
        None => Err(vec!["No command specified".to_owned()]),
    }
}

pub struct ParsedCmd {
    name: String,
    args: Vec<ParsedArg>,
}

pub struct ParsedArg {}

pub type CmdFn = &'static dyn Fn(State, ViewState) -> Result<(State, ViewState), String>;

struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    aliases: &'static [&'static str],
    help: &'static str,
    exec: CmdFn,
    // todo args & signature
}

const COMMANDS: [Command; 2] = [Command::help(), Command::exit()];

impl Command {
    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    fn matches(&self, typed: &str) -> bool {
        self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
    }

    const fn help() -> Self {
        fn show_help(state: State, view: ViewState) -> Result<(State, ViewState), String> {
            Ok((state, view.show_sidebar(Box::new(HelpSidebar::new()))))
        }

        Command {
            name: "help",
            aliases: &[],
            help: "Display this help message, or detailed help for any command.",
            exec: &show_help,
        }
    }

    const fn exit() -> Self {
        fn exit(state: State, mut view: ViewState) -> Result<(State, ViewState), String> {
            view.terminate = true;

            Ok((state, view))
        }

        Command {
            name: "exit",
            aliases: &["quit"],
            help: "Exit Sawmill (ctrl + c).",
            exec: &exit,
        }
    }
}

pub struct HelpSidebar {
    text: String,
}

impl HelpSidebar {
    pub fn new() -> Self {
        HelpSidebar {
            text: Self::render(),
        }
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
    use crate::{input::NoInput, model::Model};

    /// Run a command against the state of a session which has read nothing,
    /// as the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&NoInput, &Model::new());
        (command.exec)(State {}, view_state).unwrap()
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
            let cmd = parse(typed).unwrap();
            let exec = Dispatcher {}.dispatch(cmd).unwrap();
            let view_state = ViewState::new(&NoInput, &Model::new());
            let (_, view) = exec(State {}, view_state).unwrap();
            assert!(view.terminate, "`{typed}` did not reach exit");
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
