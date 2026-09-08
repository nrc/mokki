use std::sync::LazyLock;

use crate::{
    cmd::{Command, args::ParsedArg, cmds::COMMANDS, lookup_cmd},
    session::{Session, SidebarController, State, View, ViewState},
};

impl Command {
    pub const fn help() -> Self {
        Command {
            name: "help",
            aliases: &[],
            help: "Display this help message, or detailed help for any command.

COMMAND: a command to provide detailed help for",
            signature: "help [COMMAND]",
            exec: &show_help,
        }
    }
}

fn show_help(
    state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), String> {
    let sidebar = match args.first() {
        Some(ParsedArg::Atom(n, _)) => {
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
    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn on_press(&mut self, _c: char, _session: &mut Session, _view: &dyn View) {}
}

fn help_msg() -> String {
    let mut result = "Commands:\n\n".to_owned();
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
    use super::*;
    use crate::input::NoInput;

    /// Run a command against the state of a session which has read nothing, as
    /// the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&NoInput, crate::display::Data::None);
        (command.exec)(State::default(), view_state, Vec::new()).unwrap()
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
