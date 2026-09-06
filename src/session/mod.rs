use std::{
    fmt,
    sync::{Arc, Mutex},
};

use crate::{Options, input::Input, model::Model, tui::Tui};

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
        self.view_state.terminate = true;
    }

    pub fn close(&mut self) {
        self.view_state.hide_sidebar();
    }

    /// Whether the session has been asked to end, by `exit` or by ctrl-c.
    ///
    /// The view checks this after every event: a command ends the program by
    /// setting the flag, not by returning anything to the key which ran it.
    // todo may not need this since should be able to use the state passed by invalidate?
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
            view_state: ViewState {
                content: String::new(),
                status: Status {
                    input: String::new(),
                    summary: String::new(),
                    message: StatusMessage::None,
                },
                side_bar: None,

                shown_init_msg: false,
                shown_init_sidebar_msg: false,
                terminate: false,
            },
            history: History::default(),
            model: Model::new(),
            commands: Dispatcher {},
        }
    }

    pub fn handle_input(&mut self, input: &str, view: &dyn View) {
        // parse
        // history
        // dispatch
        // update state

        view.invalidate(&self.view_state);
    }

    pub fn complete(&mut self, input: &str) -> Vec<String> {
        // todo
        vec![]
    }

    // todo navigate history
}

#[derive(Default)]
pub struct History {
    states: Vec<State>,
    // todo abandoned forks
}

pub struct State {
    // display mode
    // filter
}

pub struct ViewState {
    content: String,
    pub status: Status,
    side_bar: Option<Box<dyn SidebarController>>,

    shown_init_msg: bool,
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
                message: StatusMessage::None,
            },
            side_bar: None,

            shown_init_msg: false,
            shown_init_sidebar_msg: false,
            terminate: false,
        }
    }

    fn show_sidebar(mut self, sidebar: Box<dyn SidebarController>) -> Self {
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
}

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

enum StatusMessage {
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

pub struct HelpSidebar {
    text: String,
}

impl HelpSidebar {
    pub fn new() -> Self {
        HelpSidebar {
            text: Self::render(),
        }
    }

    fn render() -> String {
        let mut result = String::new();
        for c in &COMMANDS {}

        result
    }
}

impl SidebarController for HelpSidebar {
    fn display(&self) -> String {
        self.text.clone()
    }

    fn on_press(&mut self, _c: char, _session: &mut Session, _view: &dyn View) {}
}

pub struct Dispatcher {}

pub struct Command {
    name: &'static str,
    help: &'static str,
    exec: &'static dyn Fn(State, ViewState) -> Result<(State, ViewState), String>,
    // todo args & signature
}

pub const COMMANDS: [Command; 2] = [Command::help(), Command::exit()];

impl Command {
    const fn help() -> Self {
        fn show_help(state: State, mut view: ViewState) -> Result<(State, ViewState), String> {
            Ok((state, view.show_sidebar(Box::new(HelpSidebar::new()))))
        }

        Command {
            name: "help",
            help: "Display this help message, or detailed help for any command.",
            exec: &show_help,
        }
    }

    const fn exit() -> Self {
        fn exit(state: State, mut view: ViewState) -> Result<(State, ViewState), String> {
            view.terminate = true;

            Ok((state, view))
        }

        Command {
            name: "exit",
            help: "Exit Sawmill (ctrl + c).",
            exec: &exit,
        }
    }
}
