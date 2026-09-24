use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    session::Session,
};

impl Command {
    /// Not written yet: the name is taken, the help lists it and tab finishes
    /// it, but running it does nothing.
    pub const fn highlight() -> Self {
        Command {
            name: "highlight",
            aliases: &[],
            help: "TODO",
            signature: "highlight",
            historic: true,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: highlight,
            complete_arg: super::no_args_complete,
        }
    }
}

fn highlight(_session: &mut Session, _args: Vec<ParsedArg>) -> Result<(), UserError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::assert_does_nothing;

    #[test]
    fn highlight_is_a_name_which_runs_and_does_nothing() {
        assert_does_nothing(&Command::highlight());
    }
}
