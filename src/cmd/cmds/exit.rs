use crate::{
    UserError,
    cmd::{Command, Shorthand, args::ParsedArg},
    session::Session,
};

impl Command {
    pub const fn exit() -> Self {
        Command {
            name: "exit",
            aliases: &["quit"],
            help: "Exit Sawmill.

`ctrl` + `c` is a shortcut.
",
            signature: "exit",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: exit,
            complete_arg: super::no_args_complete,
        }
    }
}

fn exit(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    super::no_args(&args)?;
    session.view_state.terminate = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::exec_args;

    #[test]
    fn exit_asks_the_session_to_terminate() {
        let session = exec_args(&Command::exit(), "").unwrap();
        assert!(session.view_state.terminate);
    }

    #[test]
    fn exit_with_an_argument_is_an_error_and_does_not_exit() {
        // `exit` is the one command whose mistake cannot be undone, so a line
        // which was meant to be something else must not run it.
        assert!(exec_args(&Command::exit(), "now").is_err());
    }
}
