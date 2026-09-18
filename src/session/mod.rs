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
    data::{
        display::{self, Cache},
        model::Model,
    },
    input::{Input, InputSource},
    session::view::PersistedViewState,
    tui::Tui,
};

mod history;
mod view;

pub use history::History;
pub use view::{Key, KeyPress, Selection, SidebarOverflow, SidebarScroll, View, ViewState};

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
    /// The renderings already made from the model and a state, so that walking
    /// the history back and forth does not redraw each one from scratch.
    render_cache: Cache,
}

impl Session {
    pub(crate) fn new(input: InputSource, model: Model) -> Self {
        let state = State::default();
        let mut render_cache = Cache::new();
        Session {
            view_state: ViewState::new(&input, render_cache.render(&model, &state), &state),
            undo_view_state: None,
            state,
            history: History::new(input),
            model,
            commands: Dispatcher {},
            render_cache,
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
        // The press may have changed the session under it, and a side bar put
        // up by one is filled in for the first time here.
        self.refresh_sidebar(view);
    }

    /// Show a side bar, for tests in other modules.
    ///
    /// The `help` command shows one for real, and a test can run it, but
    /// [`HelpSidebar`](crate::cmd::HelpSidebar) renders nothing yet -- so a
    /// test which needs to see side bar text has to supply its own.
    #[cfg(test)]
    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>, view: &dyn View) {
        self.view_state.show_sidebar(sidebar);
        // As a command which opened one would leave it: filled in from the
        // session, with whatever it has to say about its selection already in
        // the view's hands.
        self.refresh_sidebar(view);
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
        // A step forward from the newest frame is a step out of the walk
        // altogether: the entry in front of it is 0, the state the session was
        // in when the walk began, which is not a frame and so is not something
        // `History::next` can give back. Only the session has it, kept aside
        // in `undo_view_state`, so this is where the step lands.
        let Some(current) = self.history.current_index() else {
            return;
        };
        if current + 1 >= self.history.frames.len() {
            self.history_reset(view);
            return;
        }

        if let Some(f) = self.history.next() {
            if self.undo_view_state.is_none() {
                self.undo_view_state = Some((take(&mut self.state), self.view_state.persisted()));
            }
            self.state = f.state.clone();
            self.view_state.with_persisted(
                &mut self.render_cache,
                &self.model,
                &self.state,
                f.view_state.clone(),
            );
            self.refresh_sidebar(view);
            view.invalidate(&self.view_state());
        }
    }

    pub fn history_prev(&mut self, view: &dyn View) {
        if let Some(f) = self.history.prev() {
            if self.undo_view_state.is_none() {
                self.undo_view_state = Some((take(&mut self.state), self.view_state.persisted()));
            }
            self.state = f.state.clone();
            self.view_state.with_persisted(
                &mut self.render_cache,
                &self.model,
                &self.state,
                f.view_state.clone(),
            );
            self.refresh_sidebar(view);
            view.invalidate(&self.view_state());
        }
    }

    /// Walk the history to the entry the side bar lists as `number`: 0 for
    /// where the session is now, 1 for the frame the last command ran from.
    ///
    /// Gives back whether there was such an entry -- the number comes from the
    /// user, through `history 3` or a digit pressed in the side bar, so it may
    /// name nothing at all.
    fn goto_frame(&mut self, number: usize) -> bool {
        // 0 is not a frame but the state the walk started from, which is what
        // ending the walk puts back.
        if number == 0 {
            self.history.reset();
            if let Some((state, view_state)) = self.undo_view_state.take() {
                self.state = state;
                self.view_state.with_persisted(
                    &mut self.render_cache,
                    &self.model,
                    &self.state,
                    view_state,
                );
            }
            return true;
        }

        // The entries are numbered back from the newest, so the oldest frame
        // is numbered by how many there are and a number past that names
        // nothing.
        let Some(index) = self.history.frames.len().checked_sub(number) else {
            return false;
        };
        let Some(frame) = self.history.goto(index).cloned() else {
            return false;
        };
        if self.undo_view_state.is_none() {
            self.undo_view_state = Some((take(&mut self.state), self.view_state.persisted()));
        }
        self.state = frame.state;
        self.view_state.with_persisted(
            &mut self.render_cache,
            &self.model,
            &self.state,
            frame.view_state,
        );

        true
    }

    /// Walk the history to an entry, for a side bar whose keys pick one.
    ///
    /// Nothing happens where there is no such entry: a digit pressed at a
    /// history shorter than it is a key with nothing to do, not a mistake to
    /// report.
    pub fn select_history(&mut self, number: usize, view: &dyn View) {
        if self.goto_frame(number) {
            self.refresh_sidebar(view);
            view.invalidate(&self.view_state());
        }
    }

    pub fn history_reset(&mut self, view: &dyn View) {
        self.history.reset();
        if let Some((s, v)) = self.undo_view_state.take() {
            self.state = s;
            self.view_state
                .with_persisted(&mut self.render_cache, &self.model, &self.state, v);
            self.refresh_sidebar(view);
            view.invalidate(&self.view_state());
        }
    }

    /// Let the side bar look at the session again; see
    /// [`SidebarController::refresh`].
    ///
    /// The controller is handed what it can read -- the frames, and the state
    /// at the newest end of them -- rather than something it could run
    /// commands through.
    fn refresh_sidebar(&mut self, view: &dyn View) {
        // Cleared before the side bar is asked, so that what the view has is
        // whatever this side bar has just said: one with no selection -- the
        // help -- would otherwise be drawn with the last one's.
        view.set_sidebar_selection(None);
        // The state at the newest end of the session rather than the one on
        // the screen: a walk through the history is a look back, and the
        // session's own state is kept in `undo_view_state` to come back to --
        // so walking must not rewrite the entry the walk started from. Read
        // from the fields rather than through a method of its own, so that the
        // side bar can be borrowed out of the view state beside it.
        let state = self
            .undo_view_state
            .as_ref()
            .map_or(&self.state, |(state, _)| state);
        if let Some(side_bar) = self.view_state.side_bar.as_mut() {
            side_bar.refresh(&self.history, state, view);
        }
    }

    /// Whether a side bar has been shown since this was last called, which the
    /// view reads to move the focus onto it.
    ///
    /// Taking it is what keeps the focus from being dragged back to the side
    /// bar by every key after the one which opened it: it is the opening which
    /// moves the focus, not the side bar being there.
    pub fn take_sidebar_opened(&mut self) -> bool {
        take(&mut self.view_state.sidebar_opened)
    }

    /// The frames the session has been through, for a side bar which shows
    /// them and for the keys which walk them.
    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn history_indicator(&self) -> Option<(String, usize, usize)> {
        let (n, m) = self.history.indicator()?;
        // The line which left the session in the state it is showing, rather
        // than the one which was run from it: what is on the screen is what
        // that line did; see [`History::input_into`].
        let input = self.history.input_into(self.history.current_index()?);
        Some((input.to_owned(), n, m))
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
        let cmd = match self
            .commands
            .lookup_cmd(&command.name)
            .map_err(|e| e.shift(command.name_position))
        {
            Ok(cmd) => cmd,
            Err(e) => return self.fail(e, view),
        };

        // Where to put the session back to if the line does not run, which is
        // also the frame it goes into the history as.
        let before = (self.state.clone(), self.view_state.persisted());
        // Only a command which changes what the session shows is something to
        // walk back to. One which does not -- `help`, a side bar, `exit` --
        // adds no frame, and leaves a walk through the frames where it is
        // rather than ending it; see [`Command::historic`].
        let historic = cmd.historic();
        if historic {
            // Under the command's own name and with the spacing tidied: the
            // history is a list of what the session did, so two lines which
            // did the same thing read the same way; see [`Command::canonical`].
            self.history.push_frame(
                before.0.clone(),
                before.1.clone(),
                cmd.canonical(&command, input),
            );
            self.undo_view_state = None;
        }
        self.view_state.status.message = StatusMessage::None;

        match (cmd.exec())(
            take(&mut self.state),
            take(&mut self.view_state),
            command.args,
        ) {
            Ok((state, view_state)) => {
                self.view_state = view_state;
                self.view_state.status.update_from_state(&state);
                self.view_state.content = self.render_cache.render(&self.model, &state);
                self.state = state;
                // `clear` throws the frames away, which it cannot do itself
                // for the same reason: they are the session's.
                if take(&mut self.view_state.clear_history) {
                    self.history.clear();
                    self.undo_view_state = None;
                }
                // A command can ask for the history to be walked to a frame --
                // `history 3` does -- which it cannot do itself: the frames
                // are the session's, and the command is handed neither them
                // nor a way to reach them.
                if let Some(number) = take(&mut self.view_state.history_goto)
                    && !self.goto_frame(number)
                {
                    self.view_state.status.message =
                        StatusMessage::Error(format!("no frame {number} in the history"));
                }
                // After the state is put back, and after the command has had
                // its say: a side bar it has just opened is filled in here
                // rather than by the command, which cannot see the session.
                self.refresh_sidebar(view);
                view.invalidate(&self.view_state());
            }
            Err(e) => {
                // A line which did not run is nothing to walk back to, so the
                // frame it was given goes again; the session is put back from
                // the copy either way.
                if historic {
                    self.history.frames.pop();
                }
                let (state, view_state) = before;
                self.state = state;
                self.view_state = ViewState::from_persisted(
                    &mut self.render_cache,
                    &self.history.input,
                    &self.model,
                    &self.state,
                    view_state,
                );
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
            .lookup_cmd_for_completion(&parsed.name)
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

#[derive(Debug, Clone, Hash)]
pub struct State {
    pub columns: Vec<Column>,
    pub sort: Vec<(Column, Order)>,
    pub filter: Option<Predicate>,
    pub search: Option<String>,
}

impl State {
    /// One line saying what this state shows, for the status bar and for the
    /// history side bar -- which needs it for states the session has left, so
    /// it is worked out from the state rather than kept beside it.
    pub fn summary(&self) -> String {
        match (&self.filter, &self.search) {
            (None, None) => "Showing all events".to_owned(),
            (Some(p), None) => format!("Filter: {p}"),
            (None, Some(t)) => format!("Search: \"{t}\""),
            (Some(p), Some(t)) => format!("Search: \"{t}\"; filter: {p}"),
        }
    }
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
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq, Hash)]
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
    /// Take a fresh look at the session the side bar is shown in.
    ///
    /// Called after anything which changes the session, so that a side bar
    /// which shows the session itself -- the history does -- draws what is
    /// there now rather than what was there when it opened. A side bar of
    /// fixed text has nothing to do here.
    ///
    /// `state` is the state at the newest end of the session, which is what it
    /// is showing unless the history is being walked: a walk is a look back,
    /// and what it puts on the screen is a frame's state rather than a new one
    /// of the session's.
    ///
    /// The view is here for [`View::set_sidebar_selection`]: a side bar which
    /// has a selection works out where it is from the session, and this is
    /// where it says so.
    fn refresh(&mut self, _history: &History, _state: &State, _view: &dyn View) {}

    /// What the view does with a line of [`display`](Self::display) too wide
    /// for the panel.
    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Wrap
    }

    /// Whether opening this side bar moves the focus onto it.
    ///
    /// A side bar which is only text to read leaves the keys with the command
    /// input, so that the next command is typed without a key in between; one
    /// which is driven by keys says so, since the user has just asked for it
    /// and the keys are what it is for. `false` is the quieter of the two, so
    /// it is what a side bar which says nothing gets.
    ///
    /// A method rather than an associated const, which a trait has to do
    /// without to be object safe -- the session holds its side bar as a
    /// `Box<dyn SidebarController>`.
    fn takes_focus(&self) -> bool {
        false
    }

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
        let view = Recorder::default();
        session.show_sidebar(
            Box::new(Sidebar {
                name: "first",
                on_press,
            }),
            &view,
        );
        session.press(
            KeyPress {
                key: Key::Char('x'),
                ctrl: false,
                shift: false,
            },
            &view,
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
        // `hi` is a prefix of both `history` and `highlight`, so the user has
        // to be told which ones to choose between; the names are a list to read
        // down rather than a sentence, so they get a line of their own,
        // indented under the message.
        let (session, _) = handle("hi");
        assert_eq!(
            session.view_state.input_message,
            "^^ - `hi` is ambiguous\n- could be any of: highlight, history"
        );
    }

    #[test]
    fn a_word_which_names_several_commands_completes_to_each_of_them() {
        // Each name goes back into the line in place of the word, so what the
        // user typed around it survives being completed -- behind the line as
        // it stands, which leads every list of candidates.
        let mut session = session();
        assert_eq!(
            session.complete("hi").suggestions(),
            ["hi", "highlight ", "history "]
        );
        assert_eq!(
            session.complete("  hi x").suggestions(),
            ["  hi x", "  highlight x", "  history x"]
        );
    }

    #[test]
    fn a_whole_alias_runs_its_command_but_completes_to_every_name_it_starts() {
        // `h` is an alias of `help` and the start of `history`: typing it and
        // pressing enter runs `help`, since the word is written down as one of
        // its names rather than being half of something.
        let (ran, _) = handle("h");
        assert_eq!(ran.view_state.input_message, "");
        assert_eq!(
            ran.view_state.side_bar.as_ref().map(|s| s.title()),
            Some("Help".to_owned())
        );
        // Tab is the other question -- what the user might be typing, not what
        // the line means now -- so both commands are offered.
        let mut session = session();
        assert_eq!(
            session.complete("h").suggestions(),
            ["h", "help ", "highlight ", "history "]
        );
    }

    #[test]
    fn a_name_which_cannot_be_run_short_is_still_offered_by_tab() {
        // Two questions, two answers: `cle` runs nothing -- `clear` answers
        // only to its whole name -- while tab still finishes it, since what
        // the user is typing is plainly `clear`.
        let (ran, _) = handle("cle");
        assert_eq!(
            ran.view_state.input_message,
            "^^^ - no command matches `cle`"
        );

        let mut session = session();
        assert_eq!(session.complete("cle").suggestions(), ["cle", "clear "]);
        assert_eq!(
            session.complete("cl").suggestions(),
            ["cl", "clear ", "close "]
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
    fn the_status_bar_says_what_is_on_the_screen_from_the_first_frame() {
        // Not left blank until the first command: a session which has run
        // nothing is showing everything it has read, which is as much worth
        // saying as any state a command leaves behind.
        let session = session();
        assert!(
            session
                .view_state
                .status
                .display()
                .starts_with("Showing all events"),
            "{}",
            session.view_state.status.display()
        );
    }

    #[test]
    fn a_command_which_runs_is_recorded_in_the_history() {
        let (session, _) = handle("search one");
        assert_eq!(session.history.frames.len(), 1);
        assert_eq!(session.history.frames[0].user_input, "search one");
    }

    #[test]
    fn clear_takes_the_session_back_to_where_it_started_but_keeps_what_it_read() {
        // Everything the user has asked for goes -- the search, the frames it
        // was asked in, the walk through them -- and what the session is *of*
        // stays: the input it is reading and the events taken from it.
        let model: Model = [
            r#"{"level":"INFO","fields":{"message":"one"}}"#,
            r#"{"level":"WARN","fields":{"message":"two"}}"#,
        ]
        .iter()
        .map(|line| serde_json::from_str::<crate::data::json::Event>(line).unwrap())
        .collect();

        let mut session = Session::new(InputSource::None, model);
        let input = session.history.input.to_string();
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);
        session.history_prev(&view);
        assert!(session.history.indicator().is_some());

        session.handle_input("clear", &view);

        assert_eq!(session.state.search, None);
        assert_eq!(session.state.columns, State::default().columns);
        assert!(session.history.frames.is_empty());
        // And the walk with them, so nothing is left pointing at a frame which
        // has gone.
        assert_eq!(session.history.indicator(), None);
        assert!(session.undo_view_state.is_none());
        // The events are still there, which is what the panel is drawn from:
        // clearing is about what the session was asked to show, not about what
        // it has read.
        let rows = match &session.view_state.content {
            display::Data::Table(table) => table.rows.len(),
            display::Data::None => 0,
        };
        assert_eq!(rows, 2);
        assert_eq!(session.history.input.to_string(), input);
        // The status bar says what the session is showing again, which is
        // everything it has read.
        assert!(
            session
                .view_state
                .status
                .display()
                .starts_with("Showing all events"),
            "{}",
            session.view_state.status.display()
        );
    }

    #[test]
    fn a_shorthand_character_runs_its_command_on_the_rest_of_the_line() {
        // End to end: `` `foo bar `` is `search 'foo bar'`, spaces and all,
        // and the history says so.
        let (session, _) = handle("`foo bar");
        assert_eq!(session.state.search.as_deref(), Some("foo bar"));
        assert_eq!(session.history.frames[0].user_input, "search 'foo bar'");
        assert_eq!(session.view_state.input_message, "");

        // Including the characters which would otherwise be read as arguments:
        // the term is quoted by the character which named the command.
        let (session, _) = handle("`(a b) 'c'");
        assert_eq!(session.state.search.as_deref(), Some("(a b) 'c'"));
    }

    #[test]
    fn a_frame_keeps_the_line_under_the_command_s_own_name() {
        // What the session did rather than what was typed: `se` is `search`,
        // and the spacing is tidied on the way in; see [`Command::canonical`].
        let (session, _) = handle("  se   warn ");
        assert_eq!(session.history.frames[0].user_input, "search warn");
    }

    #[test]
    fn a_command_which_changes_nothing_is_left_out_of_the_history() {
        // `exit`, `help` and the side bars leave the session showing what it
        // was showing, so there is nothing to walk back to -- a frame for one
        // of them would be a step which undid nothing.
        for line in ["exit", "help", "history", "show"] {
            let (session, _) = handle(line);
            assert!(session.history.frames.is_empty(), "`{line}`");
        }
    }

    #[test]
    fn a_command_which_changes_nothing_leaves_a_walk_where_it_is() {
        // The user is looking at an older frame; `help` while they are there
        // must not end the walk, or the state under it would come back and
        // the frames in front of it would be thrown away by the next command.
        let mut session = session();
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);
        session.history_prev(&view);
        let walked = session.history.indicator();
        assert!(walked.is_some());

        session.handle_input("help", &view);
        assert_eq!(session.history.indicator(), walked);
        assert_eq!(session.history.frames.len(), 2);
    }

    #[test]
    fn walking_forward_from_the_newest_frame_lands_back_where_the_walk_began() {
        // The bug this is here for: the step off the newest frame gave back no
        // frame -- because entry 0 is not one -- and the session took that for
        // nothing to do, leaving the user stuck one line back from where they
        // started, with no way to the state they were in.
        let mut session = session();
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);

        session.history_prev(&view);
        session.history_prev(&view);
        assert_eq!(session.state.search, None, "the oldest frame");

        session.history_next(&view);
        assert_eq!(session.state.search.as_deref(), Some("one"));

        session.history_next(&view);
        assert_eq!(session.state.search.as_deref(), Some("two"));
        // Out of the walk, not merely at its newest frame: the indicator is
        // gone and the state put aside for it has been taken back.
        assert_eq!(session.history.indicator(), None);
        assert!(session.undo_view_state.is_none());

        // And a step further is a key with nothing to do, rather than one
        // which drops back into the frames.
        session.history_next(&view);
        assert_eq!(session.state.search.as_deref(), Some("two"));
        assert_eq!(session.history.indicator(), None);
    }
}
