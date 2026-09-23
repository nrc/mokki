use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    session::Session,
};

impl Command {
    /// Not written yet: the name is taken, the help lists it and tab finishes
    /// it, but running it does nothing.
    pub const fn reset() -> Self {
        Command {
            name: "reset",
            aliases: &[],
            help: "TODO",
            signature: "reset",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &reset,
            complete_arg: &super::no_args_complete,
        }
    }
}

fn reset(_session: &mut Session, _args: Vec<ParsedArg>) -> Result<(), UserError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::assert_does_nothing;

    #[test]
    fn reset_is_a_name_which_runs_and_does_nothing() {
        assert_does_nothing(&Command::reset());
    }
}
