use crate::{
    cmd::{Command, args::ParsedArg},
    session::{State, ViewState},
};

impl Command {
    pub const fn exit() -> Self {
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
    fn exit_asks_the_session_to_terminate() {
        let (_, view) = exec(&Command::exit());
        assert!(view.terminate);
    }
}
