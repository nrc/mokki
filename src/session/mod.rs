use std::{
    mem::take,
    sync::{Arc, Mutex},
};

use crate::{
    Error, Options, UserError,
    cmd::{
        Column, Dispatcher,
        parse::{parse, parse_for_completion},
        predicate::Predicate,
    },
    data::{display, model::Model},
    input::{Input, InputSource},
    session::view::PersistedViewState,
    tui::Tui,
};

mod history;
mod view;

pub use view::{Key, KeyPress, SidebarScroll, View, ViewState};

use history::History;
use view::StatusMessage;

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
    undo_view_state: Option<(State, PersistedViewState)>,
    history: History,
    // todo need to be able to update the model as input progresses
    model: Model,
    commands: Dispatcher,
}

impl Session {
    pub(crate) fn new(input: InputSource, model: Model) -> Self {
        let state = State::default();
        Session {
            view_state: ViewState::new(&input, display::render(&model, &state)),
            undo_view_state: None,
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

    /// Hand a key to the side bar's controller, if there is one.
    ///
    /// The controller is taken out of the view state for the call and put back
    /// after it: it is handed the whole session, which it is otherwise part of.
    /// Put back only if nothing else has been shown in the meantime -- the
    /// press can run a command, and a controller which has been replaced is
    /// one the user has moved on from.
    pub fn press(&mut self, key: KeyPress, view: &dyn View) {
        let Some(mut controller) = self.view_state.side_bar.take() else {
            return;
        };
        self.view_state.sidebar_hidden = false;
        controller.on_press(key, self, view);
        // Back it goes, unless the press has shown another side bar or closed
        // this one: either way the user has moved on from it.
        if self.view_state.side_bar.is_none() && !self.view_state.sidebar_hidden {
            self.view_state.side_bar = Some(controller);
        }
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

    pub fn history_next(&mut self, view: &dyn View) {
        if let Some(f) = self.history.next() {
            if self.undo_view_state.is_none() {
                self.undo_view_state = Some((take(&mut self.state), self.view_state.persisted()));
            }
            self.state = f.state.clone();
            self.view_state
                .with_persisted(&self.model, &self.state, f.view_state.clone());
            view.invalidate(&self.view_state());
        }
    }

    pub fn history_prev(&mut self, view: &dyn View) {
        if let Some(f) = self.history.prev() {
            if self.undo_view_state.is_none() {
                self.undo_view_state = Some((take(&mut self.state), self.view_state.persisted()));
            }
            self.state = f.state.clone();
            self.view_state
                .with_persisted(&self.model, &self.state, f.view_state.clone());
            view.invalidate(&self.view_state());
        }
    }

    pub fn history_reset(&mut self, view: &dyn View) {
        self.history.reset();
        if let Some((s, v)) = self.undo_view_state.take() {
            self.state = s;
            self.view_state.with_persisted(&self.model, &self.state, v);
            view.invalidate(&self.view_state());
        }
    }

    pub fn history_indicator(&self) -> Option<(String, usize, usize)> {
        let (n, m) = self.history.indicator()?;
        let input = self.history.current_frame()?.user_input.clone();
        Some((input, n, m))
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
        self.view_state.input_message = String::new();

        let command = match parse(input) {
            // A blank line runs nothing, but pressing enter at an empty
            // prompt is how the user says they have read what the status bar
            // is telling them: it is what takes the message away.
            Ok(None) => {
                self.history_reset(view);
                self.view_state.status.message = StatusMessage::None;
                view.invalidate(&self.view_state());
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

        self.history.push_frame(
            self.state.clone(),
            self.view_state.persisted(),
            input.to_owned(),
        );
        self.undo_view_state = None;
        self.view_state.status.message = StatusMessage::None;

        match f(
            take(&mut self.state),
            take(&mut self.view_state),
            command.args,
        ) {
            Ok((state, view_state)) => {
                self.view_state = view_state;
                self.view_state.status.update_from_state(&state);
                self.view_state.content = display::render(&self.model, &state);
                self.state = state;
                view.invalidate(&self.view_state());
            }
            Err(e) => {
                match self.history.frames.pop() {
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
                        self.view_state = ViewState::new(
                            &self.history.input,
                            display::render(&self.model, &self.state),
                        );
                    }
                }
                self.fail(e, view);
            }
        }
    }

    fn fail(&mut self, e: UserError, view: &dyn View) {
        self.history_reset(view);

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

        view.invalidate(&self.view_state());
    }

    pub fn complete(&mut self, input: &str) -> Completion {
        let parsed = match parse_for_completion(input) {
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
            Err(UserError::InputError(e)) if !e.suggestions.is_empty() => {
                // Each name the word could have been, put back in the line
                // in place of the word, behind the line as it stands.
                let (position, len) = e.span();
                let prefix: String = input.chars().take(position).collect();
                let suffix: String = input.chars().skip(position + len).collect();
                // A word at the end of the line is finished by naming it, so
                // it is followed by the space its arguments come after. One
                // with the rest of a line behind it is already followed by
                // whatever the user typed there.
                let trailing = if suffix.is_empty() { " " } else { "" };
                return Completion::Suggestions(
                    [input.to_owned()]
                        .into_iter()
                        // Past the label, which says how to read the list
                        // rather than being one of the things in it.
                        .chain(
                            e.suggestions[1..]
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

/// The contents of the side bar, and what typing does while it is shown.
///
/// `Send`, as everything reachable from a [`Session`] has to be: the session is
/// shared with the view behind an `Arc<Mutex<..>>`.
pub trait SidebarController: Send {
    fn title(&self) -> String;
    fn display(&self) -> String;
    /// Handle a key pressed while the side bar has the focus, which is every
    /// key but the ones the view keeps for itself; see [`Session::press`].
    fn on_press(&mut self, key: KeyPress, session: &mut Session, view: &dyn View);
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::data::model::Model;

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

    /// A side bar which does whatever a test has told it to do with the key it
    /// is given, so that what happens to it afterwards can be seen.
    struct Sidebar {
        name: &'static str,
        /// What to do when pressed: show the side bar it names, close this
        /// one, or nothing.
        on_press: Option<Option<&'static str>>,
    }

    impl SidebarController for Sidebar {
        fn title(&self) -> String {
            self.name.to_owned()
        }

        fn display(&self) -> String {
            self.name.to_owned()
        }

        fn on_press(&mut self, _key: KeyPress, session: &mut Session, _view: &dyn View) {
            match self.on_press {
                Some(Some(name)) => session.view_state.show_sidebar(Box::new(Sidebar {
                    name,
                    on_press: None,
                })),
                Some(None) => session.close(),
                None => {}
            }
        }
    }

    /// Press a key on a side bar which does `on_press`, and give back the
    /// title of whatever side bar is shown afterwards.
    fn press(on_press: Option<Option<&'static str>>) -> Option<String> {
        let mut session = session();
        session.show_sidebar(Box::new(Sidebar {
            name: "first",
            on_press,
        }));
        session.press(
            KeyPress {
                key: Key::Char('x'),
                ctrl: false,
                shift: false,
            },
            &Recorder::default(),
        );

        session.view_state.side_bar.as_ref().map(|s| s.title())
    }

    #[test]
    fn a_side_bar_is_still_there_after_a_key_it_did_nothing_with() {
        // It is taken out of the view state to be handed the session it is
        // part of, so putting it back is the whole of what the usual press
        // does.
        assert_eq!(press(None).as_deref(), Some("first"));
    }

    #[test]
    fn a_side_bar_which_shows_another_is_replaced_by_it() {
        assert_eq!(press(Some(Some("second"))).as_deref(), Some("second"));
    }

    #[test]
    fn a_side_bar_which_closes_itself_stays_closed() {
        // The one being pressed is missing from the view state either way, so
        // closing has to be told apart from being taken out for the press.
        assert_eq!(press(Some(None)), None);
    }

    #[test]
    fn a_key_pressed_with_no_side_bar_shown_does_nothing() {
        let mut session = session();
        session.press(
            KeyPress {
                key: Key::Char('x'),
                ctrl: false,
                shift: false,
            },
            &Recorder::default(),
        );
        assert!(!session.has_sidebar());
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
            assert!(session.history.frames.is_empty(), "{input:?}");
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
        assert!(session.history.frames.is_empty());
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
        assert_eq!(session.history.frames.len(), 1);
        assert!(session.terminated());
    }
}
