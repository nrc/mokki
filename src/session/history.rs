use crate::{
    input::InputSource,
    session::{State, view::PersistedViewState},
};

#[derive(Debug, Clone)]
pub struct History {
    pub(crate) input: InputSource,
    pub(crate) states: Vec<HistoryFrame>,
    // todo abandoned forks
}

impl History {
    pub(crate) fn new(input: InputSource) -> Self {
        History {
            input,
            states: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct HistoryFrame {
    pub(crate) state: State,
    pub(crate) view_state: PersistedViewState,
    user_input: String,
}

impl HistoryFrame {
    pub(crate) fn new(state: State, view_state: PersistedViewState, user_input: String) -> Self {
        HistoryFrame {
            state,
            view_state,
            user_input,
        }
    }
}
