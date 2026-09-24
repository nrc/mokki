use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    session::{Session, State},
};

impl Command {
    pub const fn clear() -> Self {
        Command {
            name: "clear",
            aliases: &[],
            help: "Clears the session, including history.",
            signature: "clear",
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::None,
            exec: clear,
            complete_arg: super::no_args_complete,
        }
    }
}

fn clear(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    if let Some(arg) = args.first() {
        return Err(arg.error(format!("Unexpected argument: {arg}")));
    }

    session.clear_history()?;
    session.state = State::default();

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{
            Column,
            cmds::{exec, session},
        },
        session::Order,
    };

    /// Run `clear` in a session whose state has been moved away from its
    /// default.
    fn cleared(args: &str) -> Result<Session, UserError> {
        let mut session = session();
        session.state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Level, Order::Descending)],
            filter: None,
            sort_filters: vec![Column::Span],
            search: Some("warn".to_owned()),
        };
        exec(&mut session, &Command::clear(), args)?;
        Ok(session)
    }

    #[test]
    fn clear_gives_back_the_state_a_session_starts_in() {
        let Session {
            state,
            view_state: view,
            ..
        } = cleared("").unwrap();
        let default = State::default();
        assert_eq!(state.columns, default.columns);
        assert_eq!(state.sort, default.sort);
        assert_eq!(state.filter, default.filter);
        assert_eq!(state.sort_filters, default.sort_filters);
        assert_eq!(state.search, default.search);
        assert!(!view.terminate);
    }

    #[test]
    fn clear_takes_no_arguments() {
        // A word after it is a line which means something else -- `clear
        // filter`, say -- and clearing everything would be the wrong answer to
        // it.
        let Err(error) = cleared("filter") else {
            panic!("`clear` takes nothing");
        };
        assert_eq!(
            error.message(),
            "Unexpected argument: atomic argument: `filter`"
        );
    }
}
