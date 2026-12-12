use serde::{Deserialize, Serialize};

use crate::{
    input::InputSource,
    session::{State, view::PersistedViewState},
};

/// Where the session was: a state, and what went with it on the screen.
///
/// The two travel together everywhere they outlive the moment they were in --
/// a [`Frame`], entry 0 kept aside while the history is walked, and the
/// session file -- since a state put back without the screen it was drawn with
/// would be the session half restored.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) state: State,
    /// Written as `view_state`, the name it went into session files under
    /// before it was part of a snapshot, and defaulted rather than required so
    /// that a file written before it was saved at all still reads.
    #[serde(rename = "view_state", default)]
    pub(crate) view: PersistedViewState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct History {
    pub(crate) input: InputSource,
    frames: Vec<Frame>,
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

    /// Add a frame: the state a line was run from, and the line.
    ///
    /// A line run while the history is being walked leaves the frames in front
    /// of the walk behind, since the session is no longer on its way to them.
    /// The frame walked to goes with them: it holds the state the new line is
    /// running from -- the very state being pushed here -- and the line it
    /// keeps is the one which has just been abandoned. Truncating past it
    /// would leave that state in the list twice, under a line the session did
    /// not take.
    ///
    /// Called only once the line has run, since what it throws away here
    /// cannot be put back; see
    /// [`Session::handle_input`](super::Session::handle_input).
    pub(crate) fn push_frame(&mut self, snapshot: Snapshot, user_input: String) {
        if let Some(cur) = self.current {
            // todo abandoned forks
            self.frames.truncate(cur);
            self.current = None;
        }

        self.frames.push(Frame {
            snapshot,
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

    /// The frames, oldest first, for the side bar which lists them.
    pub(crate) fn frames(&self) -> &[Frame] {
        &self.frames
    }

    pub(super) fn states_mut(&mut self) -> impl Iterator<Item = &mut State> {
        self.frames
            .iter_mut()
            .map(|frame| &mut frame.snapshot.state)
    }

    /// The number of the oldest entry, which is also how many frames there
    /// are: the entries are numbered back from 0, the state the session is in
    /// now, so the oldest frame is as far back as there are frames.
    pub(crate) fn entry_count(&self) -> usize {
        self.frames.len()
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

    /// Where the walk has got to, as an index into `frames`, or `None` while
    /// the history is not being walked.
    pub(crate) fn current_index(&self) -> Option<usize> {
        self.current
    }

    /// The frame the walk has reached, or `None` while there is no walk -- or
    /// while it points at no frame, which only a session file edited by hand
    /// can manage.
    pub(crate) fn current_frame(&self) -> Option<&Frame> {
        self.frames.get(self.current?)
    }

    /// Which entry the walk is on, by the number the side bar lists it under:
    /// 0 for the state the session is in now, 1 for the frame the last command
    /// ran from.
    ///
    /// Not walking at all is entry 0, the newest end of the history -- which is
    /// where a walk would start from and what it comes back to.
    pub(crate) fn selected_entry(&self) -> usize {
        self.current.map_or(0, |index| self.frames.len() - index)
    }

    /// Walk straight to an entry, rather than a step at a time.
    ///
    /// `number` is the entry as the side bar numbers it, counting back from
    /// the newest; `None` when there is no such entry, which is how a number
    /// the user typed is turned down. Entry 0 is not a frame but the state the
    /// session is in now, so it is turned down here too -- putting that back
    /// is the session's to do, since it is the session which kept it.
    pub(crate) fn goto_entry(&mut self, number: usize) -> Option<&Frame> {
        if number == 0 {
            return None;
        }
        let index = self.frames.len().checked_sub(number)?;
        self.current = Some(index);
        Some(&self.frames[index])
    }

    pub(crate) fn reset(&mut self) {
        self.current = None;
    }

    /// The frame one step newer, or `None` at the newest one -- where the step
    /// is out of the walk and into the state it started from, which is the
    /// session's to put back and not a frame at all. The walk is left where it
    /// is either way, so that nothing ends it by asking.
    pub(crate) fn next(&mut self) -> Option<&Frame> {
        let cur = self.current? + 1;
        if cur >= self.frames.len() {
            return None;
        }
        self.current = Some(cur);
        Some(&self.frames[cur])
    }

    pub(crate) fn prev(&mut self) -> Option<&Frame> {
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
    pub(crate) fn indicator(&self) -> Option<(usize, usize)> {
        Some((self.current? + 1, self.frames.len()))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Frame {
    /// Where the session was when this frame's line was typed -- before the
    /// line ran, not after it.
    #[serde(flatten)]
    pub(crate) snapshot: Snapshot,
    pub(crate) user_input: String,
}
