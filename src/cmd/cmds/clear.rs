use crate::{
    UserError,
    cmd::{Command, args::ParsedArg},
    data::model::Model,
    session::{State, ViewState},
};

impl Command {
    pub const fn clear() -> Self {
        Command {
            name: "clear",
            aliases: &[],
            help: "Clears the session, including history.",
            signature: "clear",
            historic: false,
            shorthand: crate::cmd::Shorthand::None,
            exec: &clear,
            complete_arg: &super::no_args_complete,
        }
    }
}

fn clear(
    _model: &Model,
    _state: State,
    mut view: ViewState,
    args: Vec<ParsedArg>,
) -> Result<(State, ViewState), UserError> {
    if let Some(arg) = args.first() {
        return Err(arg.error(format!("Unexpected argument: {arg}")));
    }

    view.clear_history = true;

    Ok((State::default(), view))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{Column, args::parse_args},
        data::display::Data,
        input::InputSource,
        session::Order,
    };

    /// Run `clear` against a state which has been moved away from its default.
    fn exec(args: Vec<ParsedArg>) -> Result<(State, ViewState), UserError> {
        let state = State {
            columns: vec![Column::Message],
            sort: vec![(Column::Level, Order::Descending)],
            filter: None,
            sort_filters: vec![Column::Span],
            search: Some("warn".to_owned()),
        };
        let view_state = ViewState::new(&InputSource::None, Data::None, &state);

        clear(&Model::new(), state, view_state, args)
    }

    #[test]
    fn clear_gives_back_the_state_a_session_starts_in() {
        let (state, view) = exec(Vec::new()).unwrap();
        let default = State::default();
        assert_eq!(state.columns, default.columns);
        assert_eq!(state.sort, default.sort);
        assert_eq!(state.filter, default.filter);
        assert_eq!(state.sort_filters, default.sort_filters);
        assert_eq!(state.search, default.search);
        // And asks the session for the half it cannot reach itself.
        assert!(view.clear_history);
        assert!(!view.terminate);
    }

    #[test]
    fn clear_takes_no_arguments() {
        // A word after it is a line which means something else -- `clear
        // filter`, say -- and clearing everything would be the wrong answer to
        // it.
        let args = parse_args("filter").unwrap();
        let Err(error) = exec(args) else {
            panic!("`clear` takes nothing");
        };
        assert_eq!(
            error.message(),
            "Unexpected argument: atomic argument: `filter`"
        );
    }
}
