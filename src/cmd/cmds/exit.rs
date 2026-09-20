use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    data::model::Model,
    session::{State, ViewState},
};

impl Command {
    pub const fn exit() -> Self {
        Command {
            name: "exit",
            aliases: &["quit"],
            help: "Exit Sawmill (ctrl + c).",
            signature: "exit",
            historic: false,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &exit,
            complete_arg: &super::no_args_complete,
        }
    }
}

fn exit(
    _model: &Model,
    state: State,
    mut view: ViewState,
    _args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    view.terminate = true;

    Ok((state, view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data::display::Data, input::InputSource};

    /// Run a command against the state of a session which has read nothing, as
    /// the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        (command.exec)(&Model::new(), State::default(), view_state, Vec::new()).unwrap()
    }

    #[test]
    fn exit_asks_the_session_to_terminate() {
        let (_, view) = exec(&Command::exit());
        assert!(view.terminate);
    }
}
