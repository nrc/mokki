use std::{
    fmt,
    mem::take,
    sync::{Arc, Mutex},
};

use crate::{
    Error, InputSource, Options, UserError,
    cmd::{Dispatcher, predicate::Predicate},
    display,
    input::Input,
    model::{Column, Model},
    tui::Tui,
};

pub struct Runtime {
    view: Box<dyn View>,
    /// Shared with the view, which drives it: the session is what the view
    /// hands commands to, and where it reads the state to draw.
    session: Arc<Mutex<Session>>,
    input: Box<dyn Input>,
}

impl Runtime {
    // todo reload from session file

    pub fn init(opts: Options) -> Result<Runtime, Error> {
        let source = opts.input();
        let mut input = source.clone().open()?;
        let model = crate::parse_input(&mut input);
        let session = Arc::new(Mutex::new(Session::new(source, model)));

        Ok(Runtime {
            view: Box::new(Tui::new(Arc::clone(&session))),
            session,
            input,
        })
    }

    pub fn run(mut self) -> Result<(), Error> {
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
    pub(crate) fn new(input: InputSource, model: Model) -> Self {
        let state = State::default();
        Session {
            view_state: ViewState::new(&input, model.render(&state)),
            state,
            history: History::new(input),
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

    /// Show a side bar, for tests in other modules.
    ///
    /// The `help` command shows one for real, and a test can run it, but
    /// [`HelpSidebar`](crate::cmd::HelpSidebar) renders nothing yet -- so a
    /// test which needs to see side bar text has to supply its own.
    #[cfg(test)]
    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>) {
        self.view_state.show_sidebar(sidebar);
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

    /// Set what the main panel shows, for tests in other modules.
    ///
    /// [`Model::render`] is what fills this in in earnest, and it renders the
    /// events the model happens to hold; a test with a particular table to
    /// draw has to put it here.
    #[cfg(test)]
    pub(crate) fn set_content(&mut self, content: display::Data) {
        self.view_state.content = content;
    }

    /// Set the input panel's message, for tests in other modules.
    ///
    /// Nothing fills this in yet -- it is where a command's answer to the line
    /// which ran it will go -- so a test which needs to see one has to put it
    /// here.
    #[cfg(test)]
    pub(crate) fn set_input_message(&mut self, message: &str) {
        self.view_state.input_message = message.to_owned();
    }

    /// Whether the session has been asked to end, by `exit` or by ctrl-c.
    ///
    /// The view does not need this any more -- it stops on the `terminate` it
    /// is handed by [`View::invalidate`] -- so this is for anything else which
    /// has to ask, such as a session file being written on the way out.
    pub fn terminated(&self) -> bool {
        self.view_state.terminate
    }

    pub fn handle_input(&mut self, input: &str, view: &dyn View) {
        let command = match crate::cmd::parse(input) {
            // A blank line runs nothing, but pressing enter at an empty
            // prompt is how the user says they have read what the status bar
            // is telling them: it is what takes the message away.
            Ok(None) => {
                self.view_state.status.message = StatusMessage::None;
                view.invalidate(&self.view_state);
                return;
            }
            Ok(Some(command)) => command,
            Err(e) => return self.fail(e, view),
        };

        // The lookup is given the word alone, so what it says about the word
        // is put back where the word was typed.
        let f = match self
            .commands
            .lookup(&command.name)
            .map_err(|e| e.shift(command.name_position))
        {
            Ok(f) => f,
            Err(e) => return self.fail(e, view),
        };

        self.history.states.push(HistoryFrame::new(
            self.state.clone(),
            self.view_state.persisted(),
            input.to_owned(),
        ));
        self.view_state.status.message = StatusMessage::None;

        match f(
            take(&mut self.state),
            take(&mut self.view_state),
            command.args,
        ) {
            Ok((state, view_state)) => {
                self.view_state = view_state;
                self.view_state.status.update_from_state(&state);
                self.view_state.content = self.model.render(&state);
                self.state = state;
                view.invalidate(&self.view_state);
            }
            Err(e) => {
                match self.history.states.pop() {
                    Some(history) => {
                        self.state = history.state;
                        self.view_state = ViewState::from_persisted(
                            &self.history.input,
                            &self.model,
                            &self.state,
                            history.view_state,
                        );
                    }
                    None => {
                        self.state = State::default();
                        self.view_state =
                            ViewState::new(&self.history.input, self.model.render(&self.state));
                    }
                }
                self.fail(e, view);
            }
        }
    }

    fn fail(&mut self, e: UserError, view: &dyn View) {
        match e {
            UserError::InputError(e) | UserError::UnclosedParen(e, _) => {
                let (position, len) = e.span();
                let mut message = format!(
                    "{}{} - {}",
                    " ".repeat(position),
                    "^".repeat(len),
                    e.message()
                );
                // What could have been typed instead goes on a line of its
                // own under the message, indented past it so that it reads as
                // part of what the message says rather than as a second
                // complaint.
                if let Some(suggestions) = e.suggestion_line() {
                    message.push('\n');
                    message.push_str(&suggestions);
                }
                self.view_state.input_message = message;
            }
            UserError::Other(s) => self.view_state.status.message = StatusMessage::Error(s),
        }

        view.invalidate(&self.view_state);
    }

    pub fn complete(&mut self, input: &str) -> Completion {
        let parsed = match crate::cmd::parse_for_completion(input) {
            Ok(Some(parsed)) => parsed,
            Ok(None) => return Completion::None,
            Err(e) => {
                self.view_state.status.set_message(format!(
                    "Error parsing user input for completion: {}",
                    e.message()
                ));
                return Completion::None;
            }
        };

        let command = match self
            .commands
            .lookup_cmd(&parsed.name)
            .map_err(|e| e.shift(parsed.name_position))
        {
            Ok(c) => c,
            Err(UserError::InputError(e)) if e.suggestions.is_some() => {
                // Each name the word could have been, put back in the line
                // in place of the word, behind the line as it stands.
                let prefix: String = input.chars().take(e.position).collect();
                let suffix: String = input.chars().skip(e.position + e.len).collect();
                // A word at the end of the line is finished by naming it, so
                // it is followed by the space its arguments come after. One
                // with the rest of a line behind it is already followed by
                // whatever the user typed there.
                let trailing = if suffix.is_empty() { " " } else { "" };
                return Completion::Suggestions(
                    [input.to_owned()]
                        .into_iter()
                        .chain(
                            e.suggestions
                                .unwrap()
                                .1
                                .iter()
                                .map(|s| format!("{prefix}{s}{trailing}{suffix}")),
                        )
                        .collect(),
                );
            }
            Err(e) => {
                self.view_state.status.set_message(format!(
                    "Error parsing user input for completion: {}",
                    e.message()
                ));
                return Completion::None;
            }
        };

        command.completions(&parsed, input)
    }

    // todo navigate history
}

#[derive(Debug, Clone, PartialEq)]
pub enum Completion {
    None,
    Suggestions(Vec<String>),
    Placeholder(String, usize),
}

#[cfg(test)]
impl Completion {
    /// The suggestions, for a completion which is a list of them.
    ///
    /// An empty list is [`Completion::None`]'s to say, so a `Suggestions`
    /// holding one is a caller which has not said what it meant.
    pub(crate) fn suggestions(&self) -> &[String] {
        match self {
            Completion::Suggestions(suggestions) => {
                assert!(!suggestions.is_empty(), "no suggestions to suggest");
                suggestions
            }
            other => panic!("not a list of suggestions: {other:?}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct History {
    input: InputSource,
    states: Vec<HistoryFrame>,
    // todo abandoned forks
}

impl History {
    fn new(input: InputSource) -> Self {
        History {
            input,
            states: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct HistoryFrame {
    state: State,
    view_state: PersistedViewState,
    user_input: String,
}

impl HistoryFrame {
    fn new(state: State, view_state: PersistedViewState, user_input: String) -> Self {
        HistoryFrame {
            state,
            view_state,
            user_input,
        }
    }
}
#[derive(Debug, Clone)]
pub struct State {
    pub columns: Vec<Column>,
    pub sort: Vec<(Column, Order)>,
    pub filter: Option<Predicate>,
    pub search: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            columns: DEFAULT_COLUMNS.to_vec(),
            sort: DEFAULT_SORT_COLUMNS.to_vec(),
            filter: None,
            search: None,
        }
    }
}

/// The direction a sort column is read in.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    #[default]
    Ascending,
    Descending,
}

impl Order {
    /// How a sort column is written in a command's arguments and reported
    /// back. Ascending is the default, so it is written by saying nothing --
    /// `sort (time -level)` and `sort (+time -level)` are the same order.
    pub fn prefix(self) -> &'static str {
        match self {
            Order::Ascending => "",
            Order::Descending => "-",
        }
    }

    /// The arrow which marks a sorted column's heading, pointing the way the
    /// values grow down the table.
    pub fn indicator(self) -> &'static str {
        match self {
            Order::Ascending => "▲",
            Order::Descending => "▼",
        }
    }
}

const DEFAULT_COLUMNS: [Column; 5] = [
    Column::Time,
    Column::Message,
    Column::Span,
    Column::Level,
    Column::Target,
];

const DEFAULT_SORT_COLUMNS: [(Column, Order); 2] = [
    (Column::Time, Order::Ascending),
    (Column::Span, Order::Ascending),
];

#[derive(Default)]
pub struct ViewState {
    pub content: display::Data,
    pub status: Status,
    pub input_message: String,
    pub side_bar: Option<Box<dyn SidebarController>>,

    shown_init_sidebar_msg: bool,
    pub terminate: bool,
}

#[derive(Debug, Clone)]
struct PersistedViewState {
    shown_init_sidebar_msg: bool,
    message: StatusMessage,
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

            shown_init_sidebar_msg: false,
            terminate: false,
        }
    }

    fn from_persisted(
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
            content: model.render(state),
            status,
            input_message: String::new(),
            side_bar: None,

            shown_init_sidebar_msg: view_state.shown_init_sidebar_msg,
            terminate: false,
        }
    }

    fn persisted(&self) -> PersistedViewState {
        PersistedViewState {
            shown_init_sidebar_msg: self.shown_init_sidebar_msg,
            message: self.status.message.clone(),
        }
    }

    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>) {
        self.side_bar = Some(sidebar);
        if !self.shown_init_sidebar_msg {
            self.status.message = StatusMessage::InitSidebar;
            self.shown_init_sidebar_msg = true;
        }
    }

    fn hide_sidebar(&mut self) {
        self.side_bar = None;
        self.status.message = StatusMessage::None;
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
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
        result.push('\n');
        result.push_str(&self.message.to_string());

        result
    }

    pub fn set_message(&mut self, msg: String) {
        self.message = StatusMessage::Text(msg);
    }

    fn update_from_state(&mut self, state: &State) {
        self.summary = match (&state.filter, &state.search) {
            (None, None) => "Showing all events".to_owned(),
            (Some(p), None) => format!("Filter: {p}"),
            (None, Some(t)) => format!("Search: \"{t}\""),
            (Some(p), Some(t)) => format!("Search: \"{t}\"; filter: {p}"),
        };
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
enum StatusMessage {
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
}

/// The contents of the side bar, and what typing does while it is shown.
///
/// `Send`, as everything reachable from a [`Session`] has to be: the session is
/// shared with the view behind an `Arc<Mutex<..>>`.
pub trait SidebarController: Send {
    fn title(&self) -> String;
    fn display(&self) -> String;
    fn on_press(&mut self, c: char, session: &mut Session, view: &dyn View);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::model::Model;

    /// A view which records what it is shown, so a session can be driven
    /// without a terminal.
    ///
    /// It keeps the status message rather than the whole state: `ViewState`
    /// holds a boxed side bar and cannot be copied, and the message is what
    /// every test here is looking at.
    #[derive(Default)]
    struct Recorder(RefCell<Vec<StatusMessage>>);

    impl View for Recorder {
        fn invalidate(&self, state: &ViewState) {
            self.0.borrow_mut().push(state.status.message.clone());
        }

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }
    }

    fn session() -> Session {
        Session::new(InputSource::None, Model::new())
    }

    /// Run a line against a fresh session, and give back both sides.
    fn handle(input: &str) -> (Session, Recorder) {
        let mut session = session();
        let view = Recorder::default();
        session.handle_input(input, &view);

        (session, view)
    }

    #[test]
    fn a_blank_line_runs_nothing_and_clears_the_status_message() {
        // Enter at an empty prompt is how a user looks at the screen without
        // asking for anything, so it must not reach a command or report a
        // problem -- and it is how they say they have read the message which
        // is there, whether that is the opening one or a command's answer.
        for input in ["", "  ", "\t"] {
            let (session, view) = handle(input);
            assert_eq!(
                session.view_state.status.message,
                StatusMessage::None,
                "{input:?}"
            );
            assert!(session.history.states.is_empty(), "{input:?}");
            // The view is told, since nothing else will tell it what changed.
            assert_eq!(*view.0.borrow(), [StatusMessage::None], "{input:?}");
        }
    }

    #[test]
    fn a_blank_line_leaves_the_message_cleared() {
        // A second one has nothing left to take away, and must not put
        // anything back in its place.
        let mut session = session();
        let view = Recorder::default();
        session.handle_input("zzz", &view);
        session.handle_input("", &view);
        session.handle_input("", &view);

        assert_eq!(session.view_state.status.message, StatusMessage::None);
    }

    #[test]
    fn a_word_which_names_no_command_is_pointed_at_under_the_line() {
        // The session carries on: the line is the user's mistake, not ours.
        // The word is in the line, so the error goes under the line with a
        // caret beneath the word rather than into the status bar.
        let (session, view) = handle("zzz");
        assert_eq!(
            session.view_state.input_message,
            "^^^ - no command matches `zzz`"
        );
        assert_eq!(session.view_state.status.message, StatusMessage::Init);
        // The view is told, or the bar would not be redrawn to show it.
        assert_eq!(view.0.borrow().len(), 1);
        assert!(!session.terminated());
        // Nothing ran, so there is nothing to undo.
        assert!(session.history.states.is_empty());
    }

    #[test]
    fn suggestions_go_under_the_message_they_belong_to() {
        // `s` is a prefix of both `search` and `sort`, so the user has to be
        // told which ones to choose between; the names are a list to read
        // down rather than a sentence, so they get a line of their own,
        // indented under the message.
        let (session, _) = handle("s");
        assert_eq!(
            session.view_state.input_message,
            "^ - `s` is ambiguous\n- could be any of: search, sort"
        );
    }

    #[test]
    fn a_word_which_names_several_commands_completes_to_each_of_them() {
        // Each name goes back into the line in place of the word, so what the
        // user typed around it survives being completed -- behind the line as
        // it stands, which leads every list of candidates.
        let mut session = session();
        assert_eq!(
            session.complete("s").suggestions(),
            ["s", "search ", "sort "]
        );
        assert_eq!(
            session.complete("  s x").suggestions(),
            ["  s x", "  search x", "  sort x"]
        );
    }

    #[test]
    fn a_half_typed_group_is_completed_rather_than_reported() {
        // A line with a group still open does not parse, which is the error
        // the prompt has to complete through: it is what every group looks
        // like while it is being typed, and saying so instead would leave the
        // user with nothing.
        let mut session = session();
        assert_eq!(
            session.complete("columns (ti").suggestions(),
            ["columns (ti", "columns (time "]
        );
        // And nothing is complained about, since it is not a mistake yet --
        // the opening message is still the one on the screen.
        assert!(
            !matches!(session.view_state.status.message, StatusMessage::Error(_)),
            "{:?}",
            session.view_state.status.message
        );
    }

    #[test]
    fn a_command_which_runs_clears_the_message_before_it() {
        // The opening message is a hint for a user who has not typed anything
        // yet; running a command answers it.
        let mut session = session();
        let view = Recorder::default();
        session.handle_input("zzz", &view);
        session.handle_input("help", &view);

        // `help` replaces it with its own message rather than leaving the
        // error up, which is the case the clearing has to happen before the
        // command for.
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::InitSidebar
        );
    }

    #[test]
    fn a_command_which_runs_is_recorded_in_the_history() {
        let (session, _) = handle("exit");
        assert_eq!(session.history.states.len(), 1);
        assert!(session.terminated());
    }
}
