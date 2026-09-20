use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    data::model::Model,
    session::{State, ViewState},
};

impl Command {
    /// Not written yet: the name is taken, the help lists it and tab finishes
    /// it, but running it does nothing.
    pub const fn spans() -> Self {
        Command {
            name: "spans",
            aliases: &[],
            help: "TODO",
            signature: "spans",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &spans,
            complete_arg: &super::no_args_complete,
        }
    }
}

fn spans(
    _model: &Model,
    state: State,
    view: ViewState,
    _args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    Ok((state, view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::assert_does_nothing;

    #[test]
    fn spans_is_a_name_which_runs_and_does_nothing() {
        assert_does_nothing(&Command::spans());
    }
}
