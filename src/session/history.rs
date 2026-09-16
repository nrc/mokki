use crate::{
    input::InputSource,
    session::{State, view::PersistedViewState},
};

#[derive(Debug, Clone)]
pub struct History {
    pub(crate) input: InputSource,
    pub(crate) frames: Vec<Frame>,
    current: Option<usize>,
}
//todo: history side panel, help messages
impl History {
    pub(crate) fn new(input: InputSource) -> Self {
        History {
            input,
            frames: Vec::new(),
            current: None,
        }
    }

    pub fn current_frame(&self) -> Option<&Frame> {
        let cur = self.current?;
        Some(&self.frames[cur])
    }

    pub fn push_frame(&mut self, state: State, view_state: PersistedViewState, user_input: String) {
        if let Some(cur) = self.current {
            // todo abandoned forks
            self.frames.truncate(cur + 1);
            self.current = None;
        }

        self.frames.push(Frame {
            state,
            view_state,
            user_input,
        });
    }

    pub fn reset(&mut self) {
        self.current = None;
    }

    pub fn next(&mut self) -> Option<&Frame> {
        let cur = self.current? + 1;
        if cur >= self.frames.len() {
            self.current = None;
            return None;
        }
        self.current = Some(cur);
        Some(&self.frames[cur])
    }

    pub fn prev(&mut self) -> Option<&Frame> {
        if self.frames.is_empty() {
            return None;
        }

        match self.current {
            None => {
                self.current = Some(self.frames.len() - 1);
                self.frames.last()
            }
            Some(0) => self.frames.first(),
            Some(cur) => {
                self.current = Some(cur - 1);
                Some(&self.frames[cur - 1])
            }
        }
    }

    /// If navigating history, returns the current (one-indexed) position in the history and the total
    /// number of history frames.
    pub fn indicator(&self) -> Option<(usize, usize)> {
        Some((self.current? + 1, self.frames.len()))
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Frame {
    pub(crate) state: State,
    pub(crate) view_state: PersistedViewState,
    pub(crate) user_input: String,
}
