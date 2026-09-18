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

impl History {
    pub(crate) fn new(input: InputSource) -> Self {
        History {
            input,
            frames: Vec::new(),
            current: None,
        }
    }

    /// Add a frame: the state a line is about to run from, and the line.
    ///
    /// A line run while the history is being walked leaves the frames in front
    /// of the walk behind, since the session is no longer on its way to them.
    /// The frame walked to goes with them: it holds the state the new line is
    /// running from -- the very state being pushed here -- and the line it
    /// keeps is the one which has just been abandoned. Truncating past it
    /// would leave that state in the list twice, under a line the session did
    /// not take.
    pub fn push_frame(&mut self, state: State, view_state: PersistedViewState, user_input: String) {
        if let Some(cur) = self.current {
            // todo abandoned forks
            self.frames.truncate(cur);
            self.current = None;
        }

        self.frames.push(Frame {
            state,
            view_state,
            user_input,
        });
    }

    /// Throw every frame away, as `clear` asks.
    ///
    /// The input the session is reading is kept: it is what the session is of,
    /// and a session which forgot it would not know what it was showing.
    pub(crate) fn clear(&mut self) {
        self.frames.clear();
        self.current = None;
    }

    /// The line which left the session in the state frame `index` holds.
    ///
    /// A frame keeps the state as it was *before* its own line ran, so what
    /// put the session into that state is the line of the frame before it --
    /// and nothing put it into the oldest one, which is where the session
    /// started. `index` may be one past the last frame, which is the state the
    /// session is in now: the line which left it there is the newest one.
    pub(crate) fn input_into(&self, index: usize) -> &str {
        match index.checked_sub(1) {
            Some(before) => &self.frames[before].user_input,
            None => "",
        }
    }

    /// Where the walk has got to, as an index into [`frames`](Self::frames),
    /// or `None` while the history is not being walked.
    pub(crate) fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// Walk straight to a frame, rather than a step at a time.
    ///
    /// `None` when there is no such frame, which is how a number the user
    /// typed is turned down.
    pub(crate) fn goto(&mut self, index: usize) -> Option<&Frame> {
        if index >= self.frames.len() {
            return None;
        }
        self.current = Some(index);
        Some(&self.frames[index])
    }

    pub fn reset(&mut self) {
        self.current = None;
    }

    /// The frame one step newer, or `None` at the newest one -- where the step
    /// is out of the walk and into the state it started from, which is the
    /// session's to put back and not a frame at all. The walk is left where it
    /// is either way, so that nothing ends it by asking.
    pub fn next(&mut self) -> Option<&Frame> {
        let cur = self.current? + 1;
        if cur >= self.frames.len() {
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
