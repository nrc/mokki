use std::{
    fmt,
    mem::take,
    sync::{Arc, Mutex},
};

use crate::{Options, cmd::Dispatcher, input::Input, model::Model, tui::Tui};

pub struct Runtime {
    view: Box<dyn View>,
    /// Shared with the view, which drives it: the session is what the view
    /// hands commands to, and where it reads the state to draw.
    session: Arc<Mutex<Session>>,
    input: Box<dyn Input>,
}

impl Runtime {
    // todo reload from session file

    pub fn init(opts: Options) -> Result<Runtime, Vec<String>> {
        let mut input = opts.input()?;
        let model = crate::parse_input(&mut input);
        let session = Arc::new(Mutex::new(Session::new(&input, model)));

        Ok(Runtime {
            view: Box::new(Tui::new(Arc::clone(&session))),
            session,
            input,
        })
    }

    pub fn run(mut self) -> Result<(), Vec<String>> {
        self.view.run()
    }
}

pub struct Session {
    state: State,
    view_state: ViewState,
    history: History,
    // todo need to be able to update the model as input progresses
    model: Model,
    commands: Dispatcher,
}

impl Session {
    fn new(input: &dyn Input, model: Model) -> Self {
        Session {
            state: State {},
            view_state: ViewState::new(input, &model),
            history: History::default(),
            model,
            commands: Dispatcher {},
        }
    }

    pub fn exit(&mut self) {
        // todo remove the exit flag from tui
        self.view_state.terminate = true;
    }

    pub fn close(&mut self) {
        self.view_state.hide_sidebar();
    }

    /// Show a side bar, for tests in other modules.
    ///
    /// Nothing shows one this way in earnest: the commands which do take the
    /// view state by value and hand it back, which only the dispatcher can.
    #[cfg(test)]
    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>) {
        let view_state = std::mem::replace(&mut self.view_state, ViewState::stub());
        self.view_state = view_state.show_sidebar(sidebar);
    }

    /// Whether a side bar is shown, for tests in other modules.
    #[cfg(test)]
    pub(crate) fn has_sidebar(&self) -> bool {
        self.view_state.side_bar.is_some()
    }

    /// What the view should be drawing.
    ///
    /// The view is handed this by [`View::invalidate`] whenever a command
    /// changes it; this is for the times it has to ask, such as after a key
    /// which changed the state without going through a command.
    pub fn view_state(&self) -> &ViewState {
        &self.view_state
    }

    /// Set the main panel's text, for tests in other modules.
    ///
    /// Only [`Model::render`] fills this in in earnest, and it is still
    /// unimplemented.
    #[cfg(test)]
    pub(crate) fn set_content(&mut self, content: &str) {
        self.view_state.content = content.to_owned();
    }

    /// Whether the session has been asked to end, by `exit` or by ctrl-c.
    ///
    /// The view does not need this any more -- it stops on the `terminate` it
    /// is handed by [`View::invalidate`] -- so this is for anything else which
    /// has to ask, such as a session file being written on the way out.
    pub fn terminated(&self) -> bool {
        self.view_state.terminate
    }

    /// A session over an empty model, for tests in other modules.
    ///
    /// [`Session::new`] cannot be used from a test yet: it renders the model,
    /// and [`Model::render`] is still unimplemented.
    #[cfg(test)]
    pub(crate) fn stub() -> Session {
        Session {
            state: State {},
            view_state: ViewState::stub(),
            history: History::default(),
            model: Model::new(),
            commands: Dispatcher {},
        }
    }

    pub fn handle_input(&mut self, input: &str, view: &dyn View) {
        //todo handle errors
        let command = crate::cmd::parse(input).unwrap();

        self.history.states.push(self.state.clone());

        //todo handle errors
        let f = self.commands.dispatch(command).unwrap();
        let (state, view_state) = f(take(&mut self.state), take(&mut self.view_state)).unwrap();
        self.state = state;
        self.view_state = view_state;
        self.view_state.content = self.model.render();

        view.invalidate(&self.view_state);
    }

    pub fn complete(&mut self, input: &str) -> Vec<String> {
        let command = crate::cmd::parse(input).unwrap();
        // todo
        vec![]
    }

    // todo navigate history
}

#[derive(Default)]
pub struct History {
    // todo command inputs
    states: Vec<State>,
    // todo abandoned forks
}

#[derive(Clone, Default)]
pub struct State {
    // display mode
    // filter
}

#[derive(Default)]
pub struct ViewState {
    content: String,
    pub status: Status,
    input_message: String,
    side_bar: Option<Box<dyn SidebarController>>,

    shown_init_sidebar_msg: bool,
    pub terminate: bool,
}

impl ViewState {
    fn new(input: &dyn Input, model: &Model) -> Self {
        ViewState {
            content: model.render(),
            status: Status {
                input: input.to_string(),
                summary: String::new(),
                message: StatusMessage::Init,
            },
            input_message: String::new(),
            side_bar: None,

            shown_init_sidebar_msg: false,
            terminate: false,
        }
    }

    pub(crate) fn show_sidebar(mut self, sidebar: Box<dyn SidebarController>) -> Self {
        self.side_bar = Some(sidebar);
        if !self.shown_init_sidebar_msg {
            self.status.message = StatusMessage::InitSidebar;
            self.shown_init_sidebar_msg = true;
        }

        self
    }

    fn hide_sidebar(&mut self) {
        self.side_bar = None;
        self.status.message = StatusMessage::None;
    }

    /// The main panel's text.
    pub fn content(&self) -> &str {
        &self.content
    }

    /// The side bar to show, or `None` when there is none: the view shows its
    /// side panel exactly when this is `Some`.
    pub fn side_bar(&self) -> Option<&dyn SidebarController> {
        self.side_bar.as_deref()
    }

    /// An empty view state, for tests in other modules.
    ///
    /// [`ViewState::new`] cannot be used from a test yet: it renders the model,
    /// and [`Model::render`] is still unimplemented.
    #[cfg(test)]
    pub(crate) fn stub() -> ViewState {
        ViewState {
            content: String::new(),
            status: Status {
                input: String::new(),
                summary: String::new(),
                message: StatusMessage::None,
            },
            input_message: String::new(),
            side_bar: None,

            shown_init_sidebar_msg: false,
            terminate: false,
        }
    }
}

#[derive(Clone, Default)]
pub struct Status {
    input: String,
    summary: String,
    message: StatusMessage,
}

impl Status {
    pub fn title(&self) -> String {
        "Sawmill".to_owned()
    }

    pub fn display(&self) -> String {
        let mut result = self.summary.clone();
        result.push_str("\n  <- ");
        result.push_str(&self.input);
        result.push_str("\n");
        result.push_str(&self.message.to_string());

        result
    }
}

#[derive(Clone, Default)]
enum StatusMessage {
    #[default]
    None,
    Init,
    InitSidebar,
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
    fn run(&mut self) -> Result<(), Vec<String>>;
}

/// The contents of the side bar, and what typing does while it is shown.
///
/// `Send`, as everything reachable from a [`Session`] has to be: the session is
/// shared with the view behind an `Arc<Mutex<..>>`.
pub trait SidebarController: Send {
    fn display(&self) -> String;
    fn on_press(&mut self, c: char, session: &mut Session, view: &dyn View);
}
