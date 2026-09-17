use std::fmt;

use crate::{
    Error,
    data::{display, model::Model},
    input::InputSource,
    session::{SidebarController, State},
};

#[derive(Default)]
pub struct ViewState {
    pub content: display::Data,
    pub status: Status,
    pub input_message: String,
    pub side_bar: Option<Box<dyn SidebarController>>,

    /// Whether the side bar has been hidden since the last time it was shown.
    ///
    /// Only [`Session::press`](crate::session::Session::press) reads it, to
    /// tell a bar which a key has just closed from one which is missing
    /// because the press is being handled with it taken out of here.
    pub(crate) sidebar_hidden: bool,
    shown_init_sidebar_msg: bool,
    pub terminate: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct PersistedViewState {
    pub(crate) shown_init_sidebar_msg: bool,
    pub(crate) message: StatusMessage,
}

impl ViewState {
    pub(crate) fn new(input: &InputSource, content: display::Data) -> Self {
        ViewState {
            content,
            status: Status {
                input: input.to_string(),
                summary: String::new(),
                message: StatusMessage::Init,
            },
            input_message: String::new(),
            side_bar: None,

            sidebar_hidden: false,
            shown_init_sidebar_msg: false,
            terminate: false,
        }
    }

    pub(crate) fn from_persisted(
        input: &InputSource,
        model: &Model,
        state: &State,
        view_state: PersistedViewState,
    ) -> Self {
        let mut status = Status {
            input: input.to_string(),
            summary: String::new(),
            message: view_state.message,
        };
        status.update_from_state(state);
        ViewState {
            content: display::render(model, state),
            status,
            input_message: String::new(),
            side_bar: None,

            sidebar_hidden: false,
            shown_init_sidebar_msg: view_state.shown_init_sidebar_msg,
            terminate: false,
        }
    }

    pub(crate) fn with_persisted(
        &mut self,
        model: &Model,
        state: &State,
        view_state: PersistedViewState,
    ) {
        self.status.message = view_state.message;
        self.status.update_from_state(state);
        self.content = display::render(model, state);
        self.input_message = String::new();
        self.shown_init_sidebar_msg = view_state.shown_init_sidebar_msg;
    }

    pub(crate) fn persisted(&self) -> PersistedViewState {
        PersistedViewState {
            shown_init_sidebar_msg: self.shown_init_sidebar_msg,
            message: self.status.message.clone(),
        }
    }

    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>) {
        self.side_bar = Some(sidebar);
        self.sidebar_hidden = false;
        if !self.shown_init_sidebar_msg {
            self.status.message = StatusMessage::InitSidebar;
            self.shown_init_sidebar_msg = true;
        }
    }

    pub(crate) fn hide_sidebar(&mut self) {
        self.side_bar = None;
        self.sidebar_hidden = true;
        self.status.message = StatusMessage::None;
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    input: String,
    summary: String,
    pub(crate) message: StatusMessage,
}

impl Status {
    pub fn title(&self) -> String {
        "Sawmill".to_owned()
    }

    pub fn display(&self) -> String {
        let mut result = self.summary.clone();
        result.push_str("\n  <- ");
        result.push_str(&self.input);
        result.push('\n');
        result.push_str(&self.message.to_string());

        result
    }

    pub fn set_message(&mut self, msg: String) {
        self.message = StatusMessage::Text(msg);
    }

    pub(crate) fn update_from_state(&mut self, state: &State) {
        self.summary = match (&state.filter, &state.search) {
            (None, None) => "Showing all events".to_owned(),
            (Some(p), None) => format!("Filter: {p}"),
            (None, Some(t)) => format!("Search: \"{t}\""),
            (Some(p), Some(t)) => format!("Search: \"{t}\"; filter: {p}"),
        };
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) enum StatusMessage {
    #[default]
    None,
    Init,
    InitSidebar,
    Text(String),
    Error(String),
}

impl fmt::Display for StatusMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StatusMessage::None => Ok(()),
            StatusMessage::Init => write!(
                f,
                "Type `help` for help with commands, <ctrl> + `c` to exit"
            ),
            StatusMessage::InitSidebar => write!(f, "<esc> to hide side bar"),
            StatusMessage::Text(s) => f.write_str(s),
            StatusMessage::Error(s) => write!(f, "** Error: {s} **"),
        }
    }
}

/// Whatever displays a [`Session`] and takes the user's input for it.
///
/// A view is constructed around the session it will drive, which it is given as
/// an `Arc<Mutex<..>>` rather than a borrow: it holds the session for as long as
/// it runs, and everything it does to it needs `&mut`.
pub trait View {
    /// Tell the view that the state it is drawing has changed.
    fn invalidate(&self, state: &ViewState);

    /// Display the session until it terminates, taking over the terminal.
    fn run(&mut self) -> Result<(), Error>;

    /// Move the side bar's contents by one step, as far as there is anywhere
    /// to move to.
    ///
    /// Called by a [`SidebarController`] handling the key which asks for it:
    /// the controller knows which of its keys scrolls, but only the view knows
    /// how tall the panel is and how far the text runs once wrapped, so
    /// whether the step happens at all is the view's to decide.
    ///
    /// Takes `&self`, as [`View::invalidate`] does and for the same reason: it
    /// is called with the session locked, from a controller the session is
    /// holding.
    ///
    /// Does nothing by default, for the views with nowhere to show a side bar.
    fn scroll_sidebar(&self, by: SidebarScroll) {
        let _ = by;
    }
}

/// One step of the side bar's scroll, in the units the view moves it by.
///
/// A page is however much the view has room for, which the controller asking
/// for one does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarScroll {
    Up,
    Down,
    PageUp,
    PageDown,
}

/// A key press on its way from the view to a [`SidebarController`].
///
/// The view's own key type is the terminal library's, which the session has no
/// business knowing about: this is as much of a press as a controller needs,
/// and a view which is not a terminal can fill it in too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress {
    pub key: Key,
    /// Whether ctrl was held down with it. Alt is missing because nothing is
    /// bound to it.
    pub ctrl: bool,
    /// Whether shift was. Worth knowing even though a [`Key::Char`] already
    /// carries it in its case: shift and the arrows walk the session's
    /// history, so a side bar which wants the arrows has to be able to tell
    /// the two apart.
    pub shift: bool,
}

/// The keys a [`SidebarController`] can be sent.
///
/// Esc is missing because it never arrives: it closes the side bar, so the view
/// keeps it. Anything with no name here -- a function key, say -- is not sent
/// at all rather than sent as something it is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Tab,
    BackTab,
    Backspace,
    Delete,
}
