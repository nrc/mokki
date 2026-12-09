use crate::{
    UserError,
    cmd::{Command, Shorthand, args::ParsedArg},
    session::{Session, State},
};

impl Command {
    pub const fn clear() -> Self {
        Command {
            name: "clear",
            aliases: &[],
            help: "Clear the session.

Includes command state and history (but not inputs).
",
            signature: "clear",
            historic: false,
            state: None,
            shorthand: Shorthand::None,
            exec: clear,
            complete_arg: super::no_args_complete,
        }
    }
}

fn clear(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    super::no_args(&args)?;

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
        session::{Order, ViewMode},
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
            search_context: 0,
            highlight: Some("fail".to_owned()),
            view: ViewMode::Spans,
            histogram: true,
            squash: crate::session::Squash {
                events: true,
                spans: true,
                unsquashed: Vec::new(),
            },
            equivalences: Default::default(),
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
        assert_eq!(state, State::default());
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
