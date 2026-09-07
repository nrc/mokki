use crate::session::{Session, SidebarController, State, View, ViewState};

pub struct Dispatcher {}

impl Dispatcher {
    pub fn dispatch(&self, cmd: ParsedCmd) -> Result<CmdFn, String> {
        let matched: Vec<_> = COMMANDS
            .iter()
            .filter(|c| c.name.starts_with(&cmd.name))
            .collect();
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
    help: &'static str,
    exec: CmdFn,
    // todo args & signature
}

const COMMANDS: [Command; 2] = [Command::help(), Command::exit()];

impl Command {
    const fn help() -> Self {
        fn show_help(state: State, view: ViewState) -> Result<(State, ViewState), String> {
            Ok((state, view.show_sidebar(Box::new(HelpSidebar::new()))))
        }

        Command {
            name: "help",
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
        let mut result = String::new();
        for c in &COMMANDS {
            result.push_str(&c.name);
            result.push('\n');
        }

        result
    }
}

impl SidebarController for HelpSidebar {
    fn title(&self) -> String {
        "help".to_owned()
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
