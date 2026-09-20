use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    data::model::Model,
    session::{State, ViewState},
};

impl Command {
    /// Not written yet: the name is taken, the help lists it and tab finishes
    /// it, but running it does nothing.
    pub const fn target() -> Self {
        Command {
            name: "target",
            aliases: &["mods"],
            help: "TODO",
            signature: "target",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &target,
            complete_arg: &super::no_args_complete,
        }
    }
}

fn target(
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
    fn target_is_a_name_which_runs_and_does_nothing() {
        assert_does_nothing(&Command::target());
        // The alias is the other word which reaches it, and no other command
        // answers to it.
        assert_eq!(
            crate::cmd::Dispatcher {}
                .lookup_cmd_for_completion("mods")
                .unwrap()
                .name,
            "target"
        );
    }
}
