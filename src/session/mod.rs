use std::{
    fmt,
    hash::Hash,
    mem::take,
    ops::Range,
    path::PathBuf,
    sync::{Arc, Mutex, mpsc::Receiver},
};

use serde::{Deserialize, Serialize};

use crate::{
    Error, Options, UserError,
    cmd::{
        Column, completion_words, lookup_cmd, lookup_cmd_for_completion,
        parse::{parse, parse_for_completion},
        predicate::Predicate,
        quote,
    },
    data::{
        display::Cache,
        equivalence::Equivalences,
        json,
        model::{EventId, Model, SpanId},
    },
    input::{CommandInput, FileInput, Input, InputSource, Output, Watcher},
    session::{
        history::Snapshot,
        persist::{SessionFile, SessionFileRef},
        reload::Reloader,
    },
};

/// Only [`Session::set_content`] needs the module itself, and only a test
/// calls that.
#[cfg(test)]
use crate::data::display;

mod history;
mod persist;
mod reload;
pub mod tree;
mod view;

pub use history::History;
pub use view::{
    Breaks, Key, Scroll, Selection, SidebarOverflow, Status, View, ViewState, ViewWaker,
};

use view::{PersistedViewState, StatusMessage};

/// Have the files the session reads reread as they change, and the view woken
/// to show it.
///
/// A view with no waker is one which could not be told about a reload, so it
/// is left reading what it read at startup.
pub fn start_reloader(session: &Arc<Mutex<Session>>, view: &dyn View, watched: Option<Watched>) {
    let Some(waker) = view.waker() else {
        return;
    };
    let mut locked = session.lock().unwrap();
    let mut reloader = Reloader::new(Arc::downgrade(session), waker);
    if let Some(Watched {
        input,
        watcher,
        changes,
    }) = watched
    {
        reloader.keep(watcher);
        reloader.start(Box::new(input), changes, locked.input_generation);
    }
    locked.view_state.status.watching = reloader.is_watching();
    locked.reloader = Some(reloader);
    // The view took its copy of the session before there was a watch to show.
    view.invalidate(locked.view_state());
}

/// Have the view woken as a command the session runs prints, so that a side
/// bar showing its output keeps up with it.
///
/// Apart from [`start_reloader`], since output is shown whether or not the
/// input is watched.
pub fn wake_on_output(session: &Session, view: &dyn View) {
    if let Some(waker) = view.waker() {
        let notify = Arc::clone(&waker);
        session
            .output
            .lock()
            .set_notify(Arc::new(move || notify.wake()));
        // A command the session started on may have printed since it was first
        // read, with nothing to wake.
        waker.wake();
    }
}

/// A session and its files for [`start_reloader`], which is `None` where there
/// is nothing to watch.
pub(crate) type Started = (Arc<Mutex<Session>>, Option<Watched>);

/// Files which have been read, and the watch on them -- started before they
/// were, so that a change made while they were being read is not missed.
pub struct Watched {
    input: FileInput,
    watcher: Watcher,
    changes: Receiver<()>,
}

/// What a reread of the input found, for [`Session::input_changed`].
///
/// Added to, unless the input was written again; see [`Input::rewritten`].
#[allow(
    clippy::large_enum_variant,
    reason = "one of these is made per reread and moved once; boxing the model \
              would buy an allocation to save a move"
)]
pub(crate) enum Reloaded {
    /// Everything the input now holds, as a model built from scratch: what
    /// was read before it is gone, along with any events which are no longer
    /// in the files.
    Whole(Model),
    /// The events which have arrived since the last look, to be added to the
    /// model already there.
    Added(Vec<json::Event>),
}

pub struct Session {
    pub state: State,
    pub view_state: ViewState,
    /// Where the session is when it is not looking back: entry 0, kept aside
    /// while the history is walked, and `None` when there is no walk going on.
    ///
    /// Entry 0 is not a frame -- no line has been run from it -- so there is
    /// nowhere in the history to keep it. It is what stepping forward out of
    /// a walk puts back, and what the session file is written from; see
    /// [`Session::save`].
    entry_zero: Option<Snapshot>,
    history: History,
    pub model: Model,
    /// Whether the model has been replaced since the view last asked; see
    /// [`Session::take_model_replaced`].
    model_replaced: bool,
    /// The renderings already made from the model and a state, so that walking
    /// the history back and forth does not redraw each one from scratch.
    render_cache: Cache,
    /// Where the session is saved after every change, or `None` for a session
    /// which is not saved at all -- one started with `--no-persist`, or
    /// whose file could not be read and was not moved aside; see [`Options::out_session_file`].
    out_file: Option<PathBuf>,
    /// What watches the input files and rereads them as they change, or
    /// `None` for a session whose input is not watched at all -- one started
    /// with `--no-watch`, or with a view which cannot be woken.
    reloader: Option<Reloader>,
    /// How many times the input has been switched by `open` or `close`.
    ///
    /// A thread rereading the files is told the count as it starts, and a
    /// reread which finds it has moved on is of files which are no longer
    /// being read; see `reload::reload`.
    input_generation: usize,
    /// The command being read, whether it was named at startup or started by
    /// `run`: its child is killed when this is dropped, which is what happens
    /// when the input is switched again. Read from by
    /// [`Session::read_command`].
    command: Option<CommandInput>,
    /// What the commands the session runs print which is not an event.
    ///
    /// The same one for every command, emptied as each starts, so that a side
    /// bar showing it goes on showing the command started in place of the
    /// last. Not saved: it is the output of a process which will be gone.
    output: Output,
}

impl Session {
    pub(crate) fn new(input: InputSource, model: Model, out_file: Option<PathBuf>) -> Self {
        // The state a session starts in, with the opening message: a new
        // session has said nothing yet, and shown no side bar.
        let showing = Snapshot {
            state: State::default(),
            view: PersistedViewState {
                message: StatusMessage::Init,
                ..PersistedViewState::default()
            },
        };
        Session::build(History::new(input), model, out_file, None, showing)
    }

    /// A session showing `showing`, with `entry_zero` kept aside if it is in
    /// the middle of a walk through `history`, reading `history.input`.
    fn build(
        history: History,
        model: Model,
        out_file: Option<PathBuf>,
        entry_zero: Option<Snapshot>,
        showing: Snapshot,
    ) -> Session {
        let mut render_cache = Cache::new();
        Session {
            view_state: ViewState::from_persisted(
                &mut render_cache,
                &history.input,
                &model,
                &showing.state,
                showing.view,
            ),
            entry_zero,
            state: showing.state,
            history,
            model,
            model_replaced: false,
            render_cache,
            out_file,
            reloader: None,
            input_generation: 0,
            command: None,
            output: Output::default(),
        }
    }

    /// A session put back as it was saved.
    ///
    /// The input does not come back with it: what the session reads is
    /// whatever has already been opened for it, which is the saved input only
    /// when the user named none -- see [`Session::init`]. The frames keep
    /// theirs pointed at what is really being read, since that is what the
    /// status bar names and what the file is saved as next time.
    ///
    /// A walk through the frames comes back with them. The saved snapshot is
    /// entry 0 whatever the history was showing, so a session saved mid-walk
    /// is put back by showing the frame the walk had reached and keeping
    /// entry 0 in [`entry_zero`](Self::entry_zero) -- which is both where
    /// stepping forward out of the walk lands and what the file is saved as
    /// next time, exactly as if the walk had been made here.
    pub(crate) fn from_file(
        input: InputSource,
        model: Model,
        out_file: Option<PathBuf>,
        saved: SessionFile,
    ) -> Session {
        let SessionFile {
            snapshot,
            mut history,
        } = saved;
        history.input = input;

        // The frame the walk had reached, if it was in the middle of one. A
        // `current` pointing at no frame is a file which has been edited into
        // nonsense; it is read as no walk rather than turned down, since there
        // is a session in it either way.
        let showing = history.current_frame().cloned();
        if showing.is_none() {
            history.reset();
        }

        let (entry_zero, showing) = match showing {
            Some(frame) => (Some(snapshot), frame.snapshot),
            None => (None, snapshot),
        };

        Session::build(history, model, out_file, entry_zero, showing)
    }

    /// The session `opts` asks for, and the view to show it in, without
    /// showing it yet.
    pub(crate) fn init(opts: Options) -> Started {
        let session_file = opts.in_session_file();
        Session::init_from(opts, session_file)
    }

    /// `session_file` is where to look for a saved session, and whether it is
    /// a file the user named rather than the guessed one.
    ///
    /// Taken as an argument rather than read from `opts`, which is where
    /// [`Session::init`] gets it: the guessed name is relative to the working
    /// directory, and a test which means to find nothing there cannot empty
    /// the working directory -- it points this at a directory of its own
    /// instead.
    fn init_from(opts: Options, (path, named): (PathBuf, bool)) -> Started {
        let (saved, unreadable) = match persist::read(&path) {
            Ok(saved) => (Some(saved), None),
            // A file which is not there yet is not a failure to read one:
            // `-s` on a session which has never been saved is naming where to
            // save it, which is the usual way to start one.
            Err(_) if !path.exists() => (None, None),
            // The default name is a guess at what might be lying in the
            // working directory, so a file there which is no session is only
            // worth a word if the session is about to be saved over it.
            Err(e) => (None, (named || opts.persist).then_some(e)),
        };

        // A session file found lying in the working directory may be anyone's,
        // so a command in it is not run without asking.
        let confirm_run = !named && matches!(opts.input(), InputSource::None);

        // Whatever the user named wins over what the session was saved from:
        // a line naming an input is a line asking to look at that input, and
        // the saved one is only what to fall back on.
        let source = match (opts.input(), &saved) {
            (InputSource::None, Some(saved)) => saved.history.input.clone(),
            (source, _) => source,
        };

        let mut problems = Vec::new();
        let mut out_file = opts.out_session_file();
        if let Some(e) = unreadable {
            // A file the user named is left alone, since whatever is in it is
            // theirs. One under the default name would be in the way of every
            // session started here, so it is moved aside.
            let moved = match named {
                true => None,
                false => persist::back_up(&path).ok().flatten(),
            };
            problems.push(match moved {
                Some(backup) => format!(
                    "The session file could not be read, so it has been moved to {}: {e}",
                    backup.display()
                ),
                None => {
                    out_file = None;
                    format!(
                        "The session file could not be read; this session will not be saved: {e}"
                    )
                }
            });
        }

        let (model, watched) = match &source {
            // A command is started once there is a session to keep it.
            InputSource::None | InputSource::CommandLine(..) => (Model::new(), None),
            // What cannot be read is said in the status bar and carried on
            // from, as `open` does: one bad line is no reason not to show the
            // rest of the log.
            InputSource::Files(paths) => {
                let watch = match opts.watch.then(|| Watcher::new(paths)).transpose() {
                    Ok(watch) => watch,
                    Err(e) => {
                        problems.push(e.to_string());
                        None
                    }
                };
                let mut model = Model::new();
                let (input, errors) = FileInput::read_into(paths.clone(), &mut model);
                problems.extend(errors.iter().map(Error::to_string));
                let watched = watch.map(|(watcher, changes)| Watched {
                    input,
                    watcher,
                    changes,
                });
                (model, watched)
            }
        };

        let mut session = match saved {
            Some(saved) => Session::from_file(source, model, out_file, saved),
            None => Session::new(source, model, out_file),
        };
        if let InputSource::CommandLine(line, dir) = session.input().clone() {
            if confirm_run {
                session.view_state.confirm_run = true;
            } else if let Err(e) = session.start_command(line, dir) {
                problems.push(e.to_string());
            }
        }
        if !problems.is_empty() {
            session.view_state.status.message = StatusMessage::Error(problems.join("; "));
        }

        (Arc::new(Mutex::new(session)), watched)
    }

    /// Start `line` in `dir` and read it, for a command the session starts on
    /// rather than one a typed line asks for.
    fn start_command(&mut self, line: String, dir: Option<PathBuf>) -> Result<(), Error> {
        let command = CommandInput::with_output(line.clone(), dir.as_deref(), self.output.clone())?;
        let message = format!("Running `{line}` (pid {})", command.pid());
        self.run_command(line, dir, command);
        self.view_state
            .set_content(self.render_cache.render(&self.model, &self.state));
        self.view_state.status.set_message(message);
        Ok(())
    }

    /// Take the user's answer to [`ViewState::confirm_run`].
    ///
    /// A command which is not run is still the session's input, so that it is
    /// not lost from the session file and `refresh` can start it.
    pub fn answer_run(&mut self, run: bool) {
        self.view_state.confirm_run = false;
        let InputSource::CommandLine(line, dir) = self.input().clone() else {
            return;
        };
        if !run {
            self.view_state
                .status
                .set_message("Command not run, use `refresh` to run it".to_owned());
        } else if let Err(e) = self.start_command(line, dir) {
            self.view_state.status.set_error(e.to_string());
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
    pub fn press(&mut self, key: Key, view: &dyn View) {
        let Some(mut controller) = self.view_state.side_bar.take() else {
            return;
        };
        self.view_state.sidebar_hidden = false;
        controller.on_press(key, self, view);
        self.view_state.put_back_sidebar(Some(controller));
        // The press may have changed the session under it, and a side bar put
        // up by one is filled in for the first time here.
        self.refresh_sidebar(view);
    }

    /// Show a side bar, for tests in other modules.
    #[cfg(test)]
    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>, view: &dyn View) {
        self.view_state.show_sidebar(sidebar);
        // As a command which opened one would leave it: filled in from the
        // session, with whatever it has to say about its selection already in
        // the view's hands.
        self.refresh_sidebar(view);
    }

    /// What the side bar has collapsed and selected, if it lists spans; see
    /// [`SidebarController::span_fold`].
    pub fn sidebar_span_fold(&self) -> Option<tree::Fold> {
        self.view_state.side_bar.as_ref()?.span_fold()
    }

    /// Have a side bar listing spans collapse and select as `fold` says; see
    /// [`SidebarController::set_span_fold`].
    pub fn set_sidebar_span_fold(&mut self, fold: &tree::Fold, view: &dyn View) {
        if let Some(side_bar) = self.view_state.side_bar.as_mut() {
            side_bar.set_span_fold(fold, view);
        }
    }

    /// Un-squash `rows`, or squash them again, from a key rather than a line:
    /// it puts no frame in the history.
    pub fn unsquash(&mut self, rows: &[CurrentSelection], unsquash: bool, view: &dyn View) {
        let unsquashed = &mut self.state.squash.unsquashed;
        match unsquash {
            true => unsquashed.extend_from_slice(rows),
            false => unsquashed.retain(|c| !rows.contains(c)),
        }
        let content = self.render_cache.render(&self.model, &self.state);
        self.view_state.set_content(content);
        self.changed(view);
    }

    /// Have the side bar follow what the main panel has selected; see
    /// [`SidebarController::set_current`]. Whether its text changed.
    pub fn set_sidebar_current(
        &mut self,
        current: Option<CurrentSelection>,
        view: &dyn View,
    ) -> bool {
        let changed = self
            .view_state
            .side_bar
            .as_mut()
            .is_some_and(|side_bar| side_bar.set_current(current));
        if changed {
            self.refresh_sidebar(view);
        }
        changed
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
    /// [`Cache::render`] is what fills this in in earnest, and it renders the
    /// events the model happens to hold; a test with a particular table to
    /// draw has to put it here.
    #[cfg(test)]
    pub(crate) fn set_content(&mut self, content: display::Data) {
        self.view_state.set_content(content);
    }

    /// Set the input panel's message, for tests in other modules.
    #[cfg(test)]
    pub(crate) fn set_input_message(&mut self, message: &str) {
        self.view_state.input_message = message.to_owned();
    }

    /// Say whether the input is being watched, for tests in other modules.
    ///
    /// Only a session with a view to wake watches anything, so a test of what
    /// the view draws for a watched input has to say so here.
    #[cfg(test)]
    pub(crate) fn set_watching(&mut self, watching: bool) {
        self.view_state.status.watching = watching;
    }

    /// What the side bar shows, for tests in other modules.
    #[cfg(test)]
    pub(crate) fn sidebar_text(&self) -> String {
        self.view_state
            .side_bar
            .as_ref()
            .expect("a side bar is shown")
            .display()
    }

    /// Where the session is now, to keep or to put back.
    fn snapshot(&self) -> Snapshot {
        Snapshot {
            state: self.state.clone(),
            view: self.view_state.persisted(),
        }
    }

    /// Put a snapshot on the screen: the state, and everything drawn from it.
    fn show(&mut self, snapshot: Snapshot) {
        self.state = snapshot.state;
        self.view_state.with_persisted(
            &mut self.render_cache,
            &self.model,
            &self.state,
            snapshot.view,
        );
    }

    /// Show a frame the walk has reached, keeping where the session was as
    /// entry 0 if this is the step which started the walk.
    fn walk_to(&mut self, snapshot: Snapshot) {
        if self.entry_zero.is_none() {
            // Taken rather than copied: the state is about to be written over
            // by the frame being walked to.
            self.entry_zero = Some(Snapshot {
                state: take(&mut self.state),
                view: self.view_state.persisted(),
            });
        }
        self.show(snapshot);
    }

    /// Take in what a reread of the input found, and put it on the screen.
    ///
    /// Returns whether anything on the screen moved, which is what says
    /// whether the view is worth waking. Nothing changed is the usual answer:
    /// a watch fires for a file being touched and for the other files in the
    /// same directory, and a session which redrew for each of those would
    /// flicker for no reason.
    ///
    /// No `view` and no [`View::invalidate`]: the caller is on another thread,
    /// where the view cannot be reached. The wake it sends instead is what
    /// brings the view round to read this for itself; see [`View::waker`].
    pub(crate) fn input_changed(&mut self, reloaded: Reloaded, errors: Vec<Error>) -> bool {
        let (before, was) = (self.model.get_hash(), self.model.event_count());
        match reloaded {
            Reloaded::Whole(model) => self.replace_model(model),
            Reloaded::Added(events) => self.model.extend(events),
        }

        let moved = self.model.get_hash() != before;
        if !moved && errors.is_empty() {
            return false;
        }

        // The problems come first when there are any: an event which did not
        // arrive is worth more than a count of the ones which did.
        self.view_state.status.message = if errors.is_empty() {
            let total = self.model.event_count();
            StatusMessage::Reloaded {
                added: total.saturating_sub(was),
                total,
            }
        } else {
            StatusMessage::Error(joined(&errors, "; "))
        };
        // After the message, which `set_content` keeps unless the table has
        // come out empty -- in which case saying so wins. The state is
        // whatever is on the screen, which mid-walk is the frame the walk has
        // reached: the events are new, but where they are being looked at from
        // is not.
        self.view_state
            .set_reloaded_content(self.render_cache.render(&self.model, &self.state));
        // Nothing is saved: the state and the history have not moved, and the
        // model is not part of the session file.
        true
    }

    /// Show `model` in place of the one there is, letting go of every id kept
    /// from that one: an id is a position in the model it came from, and in
    /// another is some other event or span, or none at all.
    fn replace_model(&mut self, model: Model) {
        self.model = model;
        self.model_replaced = true;
        self.state.squash.unsquashed.clear();
        let entry_zero = self.entry_zero.iter_mut().map(|zero| &mut zero.state);
        for state in self.history.states_mut().chain(entry_zero) {
            state.squash.unsquashed.clear();
        }
    }

    /// Read `source` in place of whatever the session was reading, for `open`
    /// and `close`.
    ///
    /// Anything the command has to say goes in the status bar before this is
    /// called, so that a problem reading the files is said over it.
    ///
    /// Files which cannot be read, and lines in them which are not events, are
    /// said in the status bar and otherwise carried on from, as a reread does:
    /// `open` has already checked that the files it was given are there, so
    /// what is left is what is in them.
    pub(crate) fn switch_input(&mut self, source: InputSource) {
        // Before anything is read: a reread of the old input which is under
        // way as this runs is of files the session is leaving, and must not
        // land on the model built here.
        self.input_generation += 1;
        self.command = None;
        let paths = match &source {
            InputSource::Files(paths) => paths.clone(),
            // `open` switches to files, and `close` leaves files or nothing;
            // a command line is switched to by `run_command` instead, since
            // it has to be started before the line is sure to run.
            InputSource::None | InputSource::CommandLine(..) => Vec::new(),
        };

        let mut errors = Vec::new();
        // Started before the files are read, as at startup, so that a change
        // made while they are being read is not missed in the gap.
        let changes = match &mut self.reloader {
            Some(reloader) if !paths.is_empty() => match reloader.watch(&paths) {
                Ok(changes) => Some(changes),
                Err(e) => {
                    errors.push(e);
                    None
                }
            },
            Some(reloader) => {
                reloader.stop();
                None
            }
            None => None,
        };

        let mut model = Model::new();
        let (input, read_errors) = FileInput::read_into(paths, &mut model);
        errors.extend(read_errors);
        self.replace_model(model);
        if let (Some(reloader), Some(changes)) = (&self.reloader, changes) {
            reloader.start(Box::new(input), changes, self.input_generation);
        }

        self.history.input = source.clone();
        self.view_state.status.set_source(source);
        self.view_state.status.watching = self.is_watching();
        if !errors.is_empty() {
            self.view_state.status.message = StatusMessage::Error(joined(&errors, "; "));
        }
    }

    /// Read the output of `input`, a command already started from `line`, in
    /// place of whatever the session was reading, for `run`.
    ///
    /// The model is what the command has printed by now, which is usually
    /// nothing; the rest is read by [`Session::read_command`].
    pub(crate) fn run_command(
        &mut self,
        line: String,
        dir: Option<PathBuf>,
        mut input: CommandInput,
    ) {
        // As in `switch_input`: a reread of the files being left must not
        // land on the model built here, and they are no longer watched.
        self.input_generation += 1;
        if let Some(reloader) = &mut self.reloader {
            reloader.stop();
        }

        self.replace_model(parse_input(&mut input));
        // Replacing a command which is still running kills it.
        self.command = Some(input);

        let source = InputSource::CommandLine(line, dir);
        self.history.input = source.clone();
        self.view_state.status.set_source(source);
        self.view_state.status.watching = self.is_watching();
    }

    /// Take in the events the command being read has printed since the last
    /// look, for the view to call as it is woken -- which the command's
    /// reader threads do as each event arrives.
    ///
    /// Returns whether anything on the screen moved, as
    /// [`Session::input_changed`] does.
    pub fn read_command(&mut self) -> bool {
        let Some(command) = &mut self.command else {
            return false;
        };
        let errors = match command.refresh() {
            Ok(()) => Vec::new(),
            Err(Error::Multiple(errors)) => errors,
            Err(e) => vec![e],
        };
        let events = std::iter::from_fn(|| command.next_event()).collect();
        self.input_changed(Reloaded::Added(events), errors)
    }

    /// Kill the command the session is reading, if it is reading one, for
    /// `refresh` to start it again.
    ///
    /// The input is left naming it: the line only stops it so that the one
    /// started in its place does not have to share anything with it -- a
    /// server's port, say -- and `run_command` is what says what is read.
    pub(crate) fn stop_command(&mut self) {
        self.command = None;
    }

    /// Where the output of the commands the session runs is kept, to start
    /// one into and to show.
    pub(crate) fn command_output(&self) -> &Output {
        &self.output
    }

    /// What the session is reading.
    pub(crate) fn input(&self) -> &InputSource {
        &self.history.input
    }

    /// Whether the input is being reread as it changes.
    fn is_watching(&self) -> bool {
        self.reloader.as_ref().is_some_and(Reloader::is_watching)
    }

    /// Tell everything which follows the session that it has moved: the file
    /// it is saved in, the side bar, and the view.
    fn changed(&mut self, view: &dyn View) {
        self.save();
        self.refresh_sidebar(view);
        view.invalidate(self.view_state());
    }

    pub fn history_next(&mut self, view: &dyn View) {
        // A step forward from the newest frame is a step out of the walk
        // altogether: the entry in front of it is 0, the state the session was
        // in when the walk began, which is not a frame and so is not something
        // `History::next` can give back. Only the session has it, kept aside
        // in `entry_zero`, so this is where the step lands -- and with no walk
        // going, there is nothing to end.
        match self.history.next() {
            Some(f) => {
                let snapshot = f.snapshot.clone();
                self.walk_to(snapshot);
                // The walk is part of the history, so where it has got to is
                // another thing the file has to be told about.
                self.changed(view);
            }
            None => self.history_reset(view),
        }
    }

    pub fn history_prev(&mut self, view: &dyn View) {
        if let Some(f) = self.history.prev() {
            let snapshot = f.snapshot.clone();
            self.walk_to(snapshot);
            self.changed(view);
        }
    }

    /// Throw the history away, for `clear`, moving the session file aside
    /// first -- the file holds everything being thrown away, and the save which
    /// follows the line would otherwise write the work out of existence.
    ///
    /// A backup which cannot be made is an error, and nothing is thrown away:
    /// better to leave the session as it is than to clear it with nothing
    /// kept.
    pub(crate) fn clear_history(&mut self) -> Result<(), UserError> {
        if let Some(path) = &self.out_file {
            let backed_up = persist::back_up(path).map_err(|e| {
                UserError::Other(format!(
                    "The session file could not be backed up, so nothing has been cleared: {e}"
                ))
            })?;
            // Said only when a file was really moved: there is nothing to
            // tell the user about a session which had not been saved yet.
            if let Some(backed_up) = backed_up {
                self.view_state
                    .status
                    .set_message(format!("Session backed up to {}", backed_up.display()));
            }
        }
        self.history.clear();
        self.entry_zero = None;
        Ok(())
    }

    /// Walk the history to the entry the side bar lists as `number`: 0 for
    /// where the session is now, 1 for the frame the last command ran from.
    ///
    /// The number comes from the user, through `history 3` or a digit pressed
    /// in the side bar, so it may name nothing at all -- which is the error,
    /// worded for whoever typed it, since that is who one of the two callers
    /// shows it to.
    ///
    /// Nothing is saved or redrawn: a command calling this is followed by
    /// both once its line has run.
    pub(crate) fn goto_entry(&mut self, number: usize) -> Result<(), UserError> {
        // 0 is not a frame but the state the walk started from, which is what
        // ending the walk puts back.
        if number == 0 {
            self.end_walk();
            return Ok(());
        }

        let snapshot = self
            .history
            .goto_entry(number)
            .ok_or_else(|| UserError::Other(format!("no frame {number} in the history")))?
            .snapshot
            .clone();
        self.walk_to(snapshot);

        Ok(())
    }

    /// Walk the history to an entry, for a side bar whose keys pick one.
    ///
    /// Nothing happens where there is no such entry: a digit pressed at a
    /// history shorter than it is a key with nothing to do, not a mistake to
    /// report.
    pub fn select_history(&mut self, number: usize, view: &dyn View) {
        if self.goto_entry(number).is_ok() {
            self.changed(view);
        }
    }

    pub fn history_reset(&mut self, view: &dyn View) {
        if self.end_walk() {
            self.changed(view);
        }
    }

    /// Stop walking the history, putting back entry 0 if a walk was going on.
    ///
    /// Returns whether there was a walk to end, which is whether anything on
    /// the screen has moved. Nothing is saved or redrawn.
    fn end_walk(&mut self) -> bool {
        self.history.reset();
        match self.entry_zero.take() {
            Some(snapshot) => {
                self.show(snapshot);
                true
            }
            None => false,
        }
    }

    /// Let the side bar look at the session again; see
    /// [`SidebarController::refresh`].
    ///
    /// The controller is handed what it can read -- the frames, and the state
    /// at the newest end of them -- rather than something it could run
    /// commands through.
    pub(crate) fn refresh_sidebar(&mut self, view: &dyn View) {
        // Cleared before the side bar is asked, so that what the view has is
        // whatever this side bar has just said: one with no selection -- the
        // help -- would otherwise be drawn with the last one's.
        view.set_sidebar_selection(None);
        // The state at the newest end of the session as well as the one on
        // the screen: a walk through the history is a look back, and the
        // session's own state is kept in `entry_zero` to come back to. Read
        // from the fields rather than through a method of its own, so that the
        // side bar can be borrowed out of the view state beside it.
        let newest = self
            .entry_zero
            .as_ref()
            .map_or(&self.state, |zero| &zero.state);
        if let Some(side_bar) = self.view_state.side_bar.as_mut() {
            side_bar.refresh(&self.model, &self.history, newest, &self.state, view);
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

    /// Whether a side bar has been shown since this was last called, whether or
    /// not it takes the focus; see [`ViewState::sidebar_new`].
    pub fn take_sidebar_new(&mut self) -> bool {
        take(&mut self.view_state.sidebar_new)
    }

    /// Whether the model has been replaced since this was last called, so that
    /// the view can let go of the ids it keeps, as `replace_model` does the
    /// session's.
    ///
    /// Not in the [`ViewState`], which a line which fails puts back: a reread
    /// which landed just before it would be missed.
    pub fn take_model_replaced(&mut self) -> bool {
        take(&mut self.model_replaced)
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

    /// Whether the session has been asked to end, by `exit` or by ctrl-c, which
    /// is what the view's loop stops on.
    pub fn terminated(&self) -> bool {
        self.view_state.terminate
    }

    /// Write the session to its file, if it has one.
    ///
    /// Called after anything which changes the history or the state, since the
    /// file is meant to be what the session is now rather than what it was
    /// when it was last asked to save. A failure is reported in the status bar
    /// and otherwise carried on from: the session is still there to be worked
    /// on, and there is nothing else to do about a file which cannot be
    /// written.
    fn save(&mut self) {
        // Cloned so that the status bar can be written to below, which the
        // borrow of the path would otherwise be in the way of.
        let Some(path) = self.out_file.clone() else {
            return;
        };

        // Entry 0 rather than what is on the screen: a walk through the
        // history is a look back, and the state the walk is showing is a
        // frame, already written as one. The state the walk started from is
        // the session's own, and kept aside in `entry_zero` while it goes on.
        let showing = self.view_state.persisted();
        let (state, view_state) = match &self.entry_zero {
            Some(zero) => (&zero.state, &zero.view),
            None => (&self.state, &showing),
        };
        // Borrowed rather than built: the file is written after every change,
        // and copying the history to write it would be the most of the work.
        let written = persist::write(
            &path,
            &SessionFileRef {
                state,
                view_state,
                history: &self.history,
            },
        );

        if let Err(e) = written {
            self.view_state.status.message =
                StatusMessage::Error(format!("This session could not be saved: {e}"));
        }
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
                view.invalidate(self.view_state());
                return;
            }
            Ok(Some(command)) => command,
            Err(e) => return self.fail(e, view),
        };

        // The lookup is given the word alone, so what it says about the word
        // is put back where the word was typed.
        let cmd = match lookup_cmd(&command.name).map_err(|e| e.shift(command.name_position)) {
            Ok(cmd) => cmd,
            Err(e) => return self.fail(e, view),
        };

        // Where to put the session back to if the line does not run, which is
        // also the frame it goes into the history as.
        let before = self.snapshot();
        // Only a command which changes what the session shows is something to
        // walk back to. One which does not -- `help`, a side bar, `exit` --
        // adds no frame, and leaves a walk through the frames where it is
        // rather than ending it; see [`Command::historic`].
        //
        // Worked out here rather than where the frame is pushed, because
        // running the line takes the parsed arguments the canonical form is
        // written from. Under the command's own name and with the spacing
        // tidied: the history is a list of what the session did, so two lines
        // which did the same thing read the same way; see
        // [`Command::canonical`].
        let canonical = cmd
            .historic(&command.args)
            .then(|| cmd.canonical(&command, input));
        // Taken out of what the command is handed, and put back after it. The
        // side bar is the session's rather than the line's: a command which
        // says nothing about it leaves the one which is open alone, and a
        // command which fails takes the whole view state down with it. This is
        // what [`Session::press`] does with it, for the same reason.
        let side_bar = self.view_state.side_bar.take();
        self.view_state.status.message = StatusMessage::None;

        match (cmd.exec())(self, command.args) {
            Ok(()) => {
                self.view_state.put_back_sidebar(side_bar);
                self.view_state.status.update_from_state(&self.state);
                self.view_state
                    .set_content(self.render_cache.render(&self.model, &self.state));
                // The frame goes in now that the line has run, rather than
                // before it: pushing one throws away the frames in front of a
                // walk, and taking it away again would not bring them back.
                if let Some(line) = canonical {
                    self.history.push_frame(before, line);
                    self.entry_zero = None;
                }
                // Before the side bar is refreshed and the view invalidated,
                // so that anything the save has to say is on the screen with
                // what the command did rather than a draw later.
                self.save();
                // After the state is put back, and after the command has had
                // its say: a side bar it has just opened is filled in here
                // rather than by the command, which cannot see the session.
                self.refresh_sidebar(view);
                view.invalidate(self.view_state());
            }
            Err(e) => {
                // A line which did not run leaves no frame and changes
                // nothing: the session is put back from the copy taken before
                // it, side bar and all, whatever the command had done to the
                // state and the view state before it gave up.
                self.state = before.state;
                self.view_state = ViewState::from_persisted(
                    &mut self.render_cache,
                    &self.history.input,
                    &self.model,
                    &self.state,
                    before.view,
                );
                self.view_state.side_bar = side_bar;
                self.view_state.status.watching = self.is_watching();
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

        view.invalidate(self.view_state());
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

        // Once the word is followed by the rest of the line, it names the
        // command the line would run -- `h se` is `help`'s argument, though
        // `h` starts `history` too -- and a word which would run nothing is
        // offered the names it could be finished as, as a word still being
        // typed is.
        let finished = !input.ends_with(parsed.name.as_str());
        let found = match finished {
            true => lookup_cmd(&parsed.name).ok(),
            false => lookup_cmd_for_completion(&parsed.name).ok(),
        };
        let Some(command) = found else {
            let words = completion_words(&parsed.name);
            if words.is_empty() {
                self.view_state.status.set_message(format!(
                    "Error parsing user input for completion: no command matches `{}`",
                    parsed.name
                ));
                return Completion::None;
            }
            // Each name put back in the line in place of the word, behind the
            // line as it stands. A word at the end of the line is finished by
            // naming it, so it is followed by the space its arguments come
            // after; one with the rest of a line behind it is already followed
            // by whatever the user typed there.
            let prefix: String = input.chars().take(parsed.name_position).collect();
            let suffix: String = input
                .chars()
                .skip(parsed.name_position + parsed.name.chars().count())
                .collect();
            let trailing = if suffix.is_empty() { " " } else { "" };
            return Completion::Suggestions(
                [input.to_owned()]
                    .into_iter()
                    .chain(
                        words
                            .into_iter()
                            .map(|w| format!("{prefix}{w}{trailing}{suffix}")),
                    )
                    .collect(),
            );
        };

        command.completions(&self.model, &self.history.input, &parsed, input)
    }
}

/// Several problems as the one message the status bar has room for.
pub(crate) fn joined<T: fmt::Display>(
    items: impl IntoIterator<Item = T>,
    separator: &str,
) -> String {
    items
        .into_iter()
        .map(|item| item.to_string())
        .collect::<Vec<_>>()
        .join(separator)
}

/// Read everything the input has for us into a fresh [`Model`].
///
/// This does not block: a command which has only just started often has nothing
/// to give yet, and the events which arrive later come in through
/// [`Session::read_command`]. Files are read by [`FileInput::read_into`]
/// instead.
fn parse_input(input: &mut dyn Input) -> Model {
    input.events().collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum Completion {
    None,
    Suggestions(Vec<String>),
    Placeholder(String, usize),
}

/// A view which draws nothing but keeps the selection it is told about, for
/// tests which drive a session by hand and read back what a side bar selected.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Blind(pub(crate) std::cell::RefCell<Option<Selection>>);

#[cfg(test)]
impl View for Blind {
    fn invalidate(&self, _state: &ViewState) {}

    fn run(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn set_sidebar_selection(&self, selection: Option<Selection>) {
        *self.0.borrow_mut() = selection;
    }
}

/// A list of suggestions, or [`Completion::None`] when the list is empty: a
/// `Suggestions` with nothing in it would be a cycle through nothing.
impl From<Vec<String>> for Completion {
    fn from(suggestions: Vec<String>) -> Completion {
        if suggestions.is_empty() {
            Completion::None
        } else {
            Completion::Suggestions(suggestions)
        }
    }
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

#[derive(Debug, Clone, PartialEq, Hash, Serialize, Deserialize)]
// A session file written by an older build can be missing a field which has
// since been added; the state it does not mention is the default one.
#[serde(default)]
pub struct State {
    pub columns: Vec<Column>,
    pub sort: Vec<(Column, Order)>,
    pub filter: Option<Predicate>,
    /// The columns a `!` in a `sort` line asked to be there: an event with
    /// nothing in one of them is left out, as if the column had been named in
    /// the filter.
    ///
    /// Kept apart from `filter` rather than folded into it so that the next
    /// `sort` line can drop the ones the last one added without touching what
    /// `filter` was asked for; the two are put together by
    /// [`State::filter_predicate`] and narrow the table as one.
    pub sort_filters: Vec<Column>,
    pub search: Option<String>,
    /// How many events either side of each one the search keeps are shown
    /// with it, in the order the table is drawn in; see `search`.
    pub search_context: usize,
    /// A term drawn in bold wherever it is found, as the search term is, but
    /// which leaves every event in the table.
    pub highlight: Option<String>,
    /// Whether the table's rows are events, spans or groups of events, set by
    /// `view` and `group`.
    ///
    /// Left out of the summary, unlike the rest, except for the grouping: the
    /// table says which it is showing by its rows.
    pub view: ViewMode,
    /// Whether each table is drawn as a count of the events holding each value
    /// of each column, rather than the events themselves; see `view`.
    pub histogram: bool,
    /// Which rows `squash` folds together where they are alike and next to
    /// each other.
    pub squash: Squash,
    /// The field names `columns eq` and `columns pr` read as one field.
    pub equivalences: Equivalences,
}

/// What `squash` folds together: events, spans, both or neither.
#[derive(Default, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Squash {
    pub events: bool,
    pub spans: bool,
    /// What `s` in the main panel has un-squashed: a squashed event by the
    /// first event of its row, and a squashed span by every span in it -- a
    /// node's children are squashed once in each span and again together, so
    /// every one of those passes has to know to leave them be.
    ///
    /// Not saved: the ids are only good for the model they were read from.
    #[serde(skip)]
    pub unsquashed: Vec<CurrentSelection>,
}

impl State {
    /// Show `view`, dropping the search's context on a switch between events
    /// and spans: it is counted in rows of the view's tables, which are much
    /// shorter in the spans view. Grouping is the events view still.
    pub(crate) fn set_view(&mut self, view: ViewMode) {
        if (view == ViewMode::Spans) != (self.view == ViewMode::Spans) {
            self.search_context = 0;
        }
        self.view = view;
    }

    /// The filter written back out, or nothing where there is none, for tests
    /// which compare it with a line.
    #[cfg(test)]
    pub(crate) fn filter_text(&self) -> String {
        self.filter
            .as_ref()
            .map_or(String::new(), |p| p.to_string())
    }

    /// One line saying what this state shows, for the status bar and for the
    /// history side bar -- which needs it for states the session has left, so
    /// it is worked out from the state rather than kept beside it.
    pub fn summary(&self) -> String {
        let summary = match (self.filter_predicate(), self.search_text()) {
            (None, None) => None,
            (Some(p), None) => Some(format!("Filter: {p}")),
            (None, Some(t)) => Some(format!("Search: {t}")),
            (Some(p), Some(t)) => Some(format!("Search: {t}; filter: {p}")),
        };
        let group = match &self.view {
            ViewMode::Grouped(columns) => Some(joined(columns, ", ")),
            _ => None,
        };
        match (summary, group) {
            (None, None) => "Showing all events".to_owned(),
            (Some(s), None) => s,
            (None, Some(g)) => format!("Grouped by: {g}"),
            (Some(s), Some(g)) => format!("{s}; group: {g}"),
        }
    }

    /// The search term and its context, as the summary and `show` write
    /// them.
    ///
    /// Quoted the way a predicate's strings are, so a term holding a quote or
    /// a newline is one line of text which could be typed back in rather than
    /// something which breaks the bar.
    pub fn search_text(&self) -> Option<String> {
        let term = quote(self.search.as_ref()?, '"');
        Some(match self.search_context {
            0 => term,
            n => format!("{term}, with context {n}"),
        })
    }

    /// Everything the table is filtered by as one predicate: what `filter`
    /// was asked for, and the columns a `sort` line required.
    ///
    /// This is what the filter is *said* to be. It is not what
    /// `data::filter::shown` tests -- that reads the two parts directly,
    /// rather than building this for every event -- so a change here is a
    /// change there.
    pub fn filter_predicate(&self) -> Option<Predicate> {
        self.sort_filters.iter().fold(self.filter.clone(), |p, c| {
            Predicate::both(p, Some(Predicate::column(c.clone())))
        })
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            columns: DEFAULT_COLUMNS.to_vec(),
            sort: DEFAULT_SORT_COLUMNS.to_vec(),
            filter: None,
            sort_filters: Vec::new(),
            search: None,
            search_context: 0,
            highlight: None,
            view: ViewMode::default(),
            histogram: false,
            squash: Squash::default(),
            equivalences: Equivalences::default(),
        }
    }
}

/// What a row of the table is, as `view` names it.
#[derive(Default, Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    Events,
    #[default]
    Spans,
    /// The columns events are grouped by, set by `group`: one column, or the
    /// fields a `group(ID)` stands for. Never empty: ungrouped is `Events`.
    Grouped(Vec<Column>),
}

impl ViewMode {
    /// Every mode that can be switched to using the `view` command, in the order completion offers them.
    pub const SWITCHABLE: [ViewMode; 2] = [ViewMode::Events, ViewMode::Spans];
}

impl fmt::Display for ViewMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ViewMode::Events => write!(f, "events"),
            ViewMode::Spans => write!(f, "spans"),
            ViewMode::Grouped(columns) => write!(f, "grouped by {}", joined(columns, ", ")),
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

/// What the main panel has selected, for a side bar which follows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CurrentSelection {
    Span(SpanId),
    Event(EventId),
}

/// The contents of the side bar, and what typing does while it is shown.
///
/// `Send`, as everything reachable from a [`Session`] has to be: the session is
/// shared with the view behind an `Arc<Mutex<..>>`.
pub trait SidebarController: Send {
    /// Take a fresh look at the session the side bar is shown in.
    ///
    /// Called after every line, every step through the history and every wake
    /// of the view, so that a side bar which shows the session itself -- the
    /// history does -- draws what is there now rather than what was there when
    /// it opened. A side bar of fixed text has nothing to do here.
    ///
    /// `newest` is the state at the newest end of the session, and `shown` the
    /// one on the screen. They are the same unless the history is being
    /// walked: a walk is a look back, and what it puts on the screen is a
    /// frame's state rather than a new one of the session's. A side bar about
    /// the session's history wants the first -- the entry the walk started
    /// from must not follow the screen -- and one about what is on the screen
    /// wants the second.
    ///
    /// `model` is everything read so far, for a side bar which lists what is
    /// in the input -- which grows under it as the input is reread.
    ///
    /// The view is here for [`View::set_sidebar_selection`]: a side bar which
    /// has a selection works out where it is from the session, and this is
    /// where it says so.
    fn refresh(
        &mut self,
        _model: &Model,
        _history: &History,
        _newest: &State,
        _shown: &State,
        _view: &dyn View,
    ) {
    }

    /// What the view does with a line of [`display`](Self::display) too wide
    /// for the panel.
    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::WRAP
    }

    /// The lines of [`display`](Self::display) which are cut short where
    /// [`overflow`](Self::overflow) wraps the rest. None by default.
    fn cut(&self) -> Range<usize> {
        0..0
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

    /// Whether the view shows the end of the text as the side bar opens, and
    /// keeps showing it as the text grows, rather than starting at the top --
    /// until the user scrolls away from the end, and again once they scroll
    /// back to it. For a side bar whose newest lines are at the bottom and
    /// are what it is open to watch.
    fn tails(&self) -> bool {
        false
    }

    /// The lines of [`display`](Self::display) drawn picked out, apart from
    /// the selection: the things in a list which are chosen, where the
    /// selection is the one the keys are on.
    ///
    /// Counted in the lines as written, and drawn on every row the view
    /// fits each into. None by default.
    fn marked(&self) -> Vec<usize> {
        Vec::new()
    }

    /// The parts of lines of [`display`](Self::display) drawn in bold, as a
    /// line and the characters of it.
    ///
    /// Counted in the lines as written, and followed onto whatever lines the
    /// view wraps them into. None by default.
    fn bold(&self) -> Vec<(usize, Range<usize>)> {
        Vec::new()
    }

    /// Where lines of [`display`](Self::display) too wide for the panel are
    /// broken rather than cut short. Only for [`SidebarOverflow::Truncate`],
    /// and none by default.
    fn breaks(&self) -> Vec<Breaks> {
        Vec::new()
    }

    /// The name of the command which opened the side bar, which `reset` of
    /// that command closes it by.
    ///
    /// The side bar's own to say rather than recorded as it is shown: it is
    /// taken out of the view state while a line runs, and `reset` has to know
    /// whose it is from there; see [`ViewState::close_sidebar_of`].
    fn command(&self) -> &'static str;

    /// What is collapsed and selected, for a side bar listing spans: the
    /// spans view keeps its tree in step with it while both are shown. `None`
    /// for any other side bar.
    fn span_fold(&self) -> Option<tree::Fold> {
        None
    }

    /// Collapse and select as the spans view has, for a side bar listing
    /// spans; nothing for any other.
    fn set_span_fold(&mut self, _fold: &tree::Fold, _view: &dyn View) {}

    /// Follow what the main panel has selected, and say whether that changes
    /// what the side bar shows; nothing for a side bar which does not follow
    /// it.
    fn set_current(&mut self, _current: Option<CurrentSelection>) -> bool {
        false
    }

    fn title(&self) -> String;
    fn display(&self) -> String;
    /// Handle a key pressed while the side bar has the focus, which is every
    /// key but the ones the view keeps for itself; see [`Session::press`].
    fn on_press(&mut self, key: Key, session: &mut Session, view: &dyn View);
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fmt, fs, path::Path};

    use super::*;
    use crate::{
        data::{json, model::Model},
        session::view::PersistedViewState,
    };

    /// A snapshot of a state with nothing to say about the screen it was on,
    /// which is what the tests here push frames of.
    fn snapshot(state: State) -> Snapshot {
        Snapshot {
            state,
            view: PersistedViewState::default(),
        }
    }

    /// An input over a fixed list of events, so that the tests here do not have
    /// to go through a file or a command to get one.
    struct Fake(Vec<json::Event>);

    impl fmt::Display for Fake {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fake")
        }
    }

    impl Input for Fake {
        fn refresh(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn next_event(&mut self) -> Option<json::Event> {
            if self.0.is_empty() {
                None
            } else {
                Some(self.0.remove(0))
            }
        }
    }

    fn fake(lines: &[&str]) -> Fake {
        Fake(
            lines
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        )
    }

    #[test]
    fn every_event_in_the_input_reaches_the_model() {
        let mut input = fake(&[
            r#"{"level":"INFO","fields":{"message":"one"}}"#,
            r#"{"level":"WARN","fields":{"message":"two"}}"#,
        ]);
        let model = parse_input(&mut input);

        assert_eq!(model.event_count(), 2);
        // Drained, not copied: the events are the model's now, and refreshing
        // the input must not hand the same ones over again.
        assert!(input.next_event().is_none());
    }

    #[test]
    fn an_input_with_nothing_yet_gives_an_empty_model() {
        // The ordinary case for a command, which has barely started running by
        // the time we read it.
        let model = parse_input(&mut fake(&[]));
        assert_eq!(model.event_count(), 0);
    }

    /// A model of one event per message, for handing to `input_changed`.
    fn model_of(messages: &[&str]) -> Model {
        Model::from_lines(
            messages
                .iter()
                .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}"}}}}"#)),
        )
    }

    /// The rows the main panel would draw for a session: in the spans view,
    /// everything under the root, whose own row is no event.
    fn rows(session: &Session) -> usize {
        match &session.view_state.content.kind {
            display::DataKind::Table(table) => table.rows.len(),
            display::DataKind::Tree(tree) => tree.root.rows().count() - 1,
            _ => 0,
        }
    }

    #[test]
    fn a_reread_which_found_more_events_shows_them_and_says_how_many() {
        let mut session = session();
        assert!(session.input_changed(Reloaded::Whole(model_of(&["one", "two"])), Vec::new()));

        assert_eq!(session.model.event_count(), 2);
        assert_eq!(rows(&session), 2);
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Reloaded { added: 2, total: 2 }
        );
    }

    #[test]
    fn a_reread_which_found_the_same_events_changes_nothing() {
        // The usual answer: a watch fires for the file being touched and for
        // the files beside it, and a session which redrew for every one of
        // those would flicker for no reason. The view is not woken either --
        // that is what the `false` is for.
        let mut session = session();
        session.input_changed(Reloaded::Whole(model_of(&["one"])), Vec::new());
        session.view_state.status.message = StatusMessage::Text("something else".to_owned());

        assert!(!session.input_changed(Reloaded::Whole(model_of(&["one"])), Vec::new()));
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Text("something else".to_owned()),
            "an unchanged input has nothing to say"
        );
    }

    #[test]
    fn a_file_rewritten_shorter_loses_the_events_which_went_with_it() {
        // Why the model is built again from scratch rather than added to: the
        // events which are no longer in the file are no longer anywhere.
        let mut session = session();
        session.input_changed(Reloaded::Whole(model_of(&["one", "two"])), Vec::new());

        assert!(session.input_changed(Reloaded::Whole(model_of(&["one"])), Vec::new()));
        assert_eq!(session.model.event_count(), 1);
        assert_eq!(rows(&session), 1);
        // Nothing was added, so the message counts what is there instead.
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Reloaded { added: 0, total: 1 }
        );
    }

    #[test]
    fn events_which_only_arrived_are_added_to_what_is_already_there() {
        // The usual kind of reread, of an input which was added to rather
        // than written again; see `Input::rewritten`.
        let mut session = session();
        session.input_changed(Reloaded::Whole(model_of(&["one"])), Vec::new());

        let added = fake(&[r#"{"level":"WARN","fields":{"message":"two"}}"#]).0;
        assert!(session.input_changed(Reloaded::Added(added), Vec::new()));
        assert_eq!(session.model.event_count(), 2);
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Reloaded { added: 1, total: 2 }
        );
    }

    #[test]
    fn a_reread_which_went_wrong_says_so_and_the_session_carries_on() {
        // A file which has gone away, or a line half-written when we looked.
        // It is worth waking the view for even though the events did not
        // change, since the message is the only sign of it.
        let mut session = session();
        let errors = vec![Error::Json("a.log".to_owned(), 2, "bad".to_owned())];

        assert!(session.input_changed(Reloaded::Whole(Model::new()), errors));
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Error("a.log:2: bad".to_owned())
        );
    }

    #[test]
    fn every_problem_with_a_reread_is_reported_rather_than_just_the_first() {
        let mut session = session();
        let errors = vec![
            Error::Json("a.log".to_owned(), 1, "first".to_owned()),
            Error::Json("a.log".to_owned(), 2, "second".to_owned()),
        ];

        session.input_changed(Reloaded::Whole(model_of(&["one"])), errors);
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Error("a.log:1: first; a.log:2: second".to_owned()),
            "the count of new events gives way to what went wrong"
        );
    }

    #[test]
    fn events_which_the_filter_leaves_out_still_arrive_in_the_model() {
        // The state is whatever is on the screen, filter and all: a reread
        // renders through it rather than around it.
        let mut session = session();
        session.state.search = Some("two".to_owned());
        assert!(session.input_changed(Reloaded::Whole(model_of(&["one", "two"])), Vec::new()));

        assert_eq!(session.model.event_count(), 2);
        assert_eq!(rows(&session), 1, "only the event searched for is shown");
    }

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
        Session::new(InputSource::None, Model::new(), None)
    }

    /// A session which saves, and the directory it saves into -- which has to
    /// outlive it, since it takes its files with it when it is dropped.
    fn saving_session(dir: &crate::TempDir) -> (Session, PathBuf) {
        let path = dir.path("session.json");
        let session = Session::new(InputSource::None, Model::new(), Some(path.clone()));
        (session, path)
    }

    /// What is in the session file, as the session would read it back.
    fn saved(path: &Path) -> SessionFile {
        let json = std::fs::read_to_string(path).unwrap();
        serde_json::from_str(&json).unwrap()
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
        fn command(&self) -> &'static str {
            self.name
        }

        fn title(&self) -> String {
            self.name.to_owned()
        }

        fn display(&self) -> String {
            self.name.to_owned()
        }

        fn on_press(&mut self, _key: Key, session: &mut Session, _view: &dyn View) {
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
        session.press(Key::Char('x'), &view);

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
        session.press(Key::Char('x'), &Recorder::default());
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
            assert!(session.history.frames().is_empty(), "{input:?}");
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
        assert!(session.history.frames().is_empty());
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
                .summary()
                .starts_with("Showing all events"),
            "{}",
            session.view_state.status.summary()
        );
    }

    #[test]
    fn a_command_which_runs_is_recorded_in_the_history() {
        let (session, _) = handle("search one");
        assert_eq!(session.history.frames().len(), 1);
        assert_eq!(session.history.frames()[0].user_input, "search one");
    }

    #[test]
    fn clear_takes_the_session_back_to_where_it_started_but_keeps_what_it_read() {
        // Everything the user has asked for goes -- the search, the frames it
        // was asked in, the walk through them -- and what the session is *of*
        // stays: the input it is reading and the events taken from it.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"one"}}"#,
            r#"{"level":"WARN","fields":{"message":"two"}}"#,
        ]);

        let mut session = Session::new(InputSource::None, model, None);
        let input = session.history.input.to_string();
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);
        session.history_prev(&view);
        assert!(session.history.indicator().is_some());

        session.handle_input("clear", &view);

        assert_eq!(session.state.search, None);
        assert_eq!(session.state.columns, State::default().columns);
        assert!(session.history.frames().is_empty());
        // And the walk with them, so nothing is left pointing at a frame which
        // has gone.
        assert_eq!(session.history.indicator(), None);
        assert!(session.entry_zero.is_none());
        // The events are still there, which is what the panel is drawn from:
        // clearing is about what the session was asked to show, not about what
        // it has read.
        assert_eq!(rows(&session), 2);
        assert_eq!(session.history.input.to_string(), input);
        // The status bar says what the session is showing again, which is
        // everything it has read.
        assert!(
            session
                .view_state
                .status
                .summary()
                .starts_with("Showing all events"),
            "{}",
            session.view_state.status.summary()
        );
    }

    #[test]
    fn a_search_term_is_quoted_in_the_summary_rather_than_pasted_into_it() {
        // The bar says what the session is showing as a line which could be
        // typed back in, so a term holding a newline is written as one rather
        // than as a second line of bar.
        let state = State {
            search: Some("a\nb".to_owned()),
            ..State::default()
        };
        assert_eq!(state.summary(), r#"Search: "a\nb""#);
        // The quote the term does not hold needs no escape, which is what
        // keeps the usual case readable.
        let state = State {
            search: Some("it's".to_owned()),
            ..State::default()
        };
        assert_eq!(state.summary(), r#"Search: "it's""#);
    }

    #[test]
    fn a_line_which_leaves_no_events_says_so_in_the_status_bar() {
        // A table with no rows is drawn as an empty panel, so the message is
        // the only thing which says why; it replaces whatever the command had
        // to say, since a set sort order over a blank panel explains nothing.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"one"}}"#,
            r#"{"level":"WARN","fields":{"message":"two"}}"#,
        ]);

        let mut session = Session::new(InputSource::None, model, None);
        let view = Recorder::default();

        session.handle_input("search nothing", &view);
        assert_eq!(session.view_state.status.message, StatusMessage::NoEvents);
        assert!(session.view_state.content.is_empty_table());

        // And the message goes again as soon as there is something to show.
        session.handle_input("search one", &view);
        assert_eq!(session.view_state.status.message, StatusMessage::None);
    }

    #[test]
    fn what_show_says_is_kept_over_a_table_with_no_events() {
        // It answers a question the user asked -- very likely why the table
        // is empty -- which saying that the table is empty does not.
        let model = Model::from_lines([r#"{"level":"INFO","fields":{"message":"one"}}"#]);
        let mut session = Session::new(InputSource::None, model, None);
        let view = Recorder::default();

        session.handle_input("search nothing", &view);
        session.handle_input("show search", &view);
        assert!(session.view_state.content.is_empty_table());
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Show(r#"Search: "nothing""#.to_owned())
        );
    }

    #[test]
    fn a_session_with_no_events_at_all_is_not_a_search_which_found_none() {
        // `DataKind::None` is a model which has read nothing -- a command still
        // starting up -- and the opening message belongs there; only events
        // which were read and then left out are events not found.
        let (session, _) = handle("search nothing");
        assert!(matches!(
            session.view_state.content.kind,
            display::DataKind::None
        ));
        assert_eq!(session.view_state.status.message, StatusMessage::None);
    }

    #[test]
    fn a_shorthand_character_runs_its_command_on_the_rest_of_the_line() {
        // End to end: `` `foo bar `` is `search 'foo bar'`, spaces and all,
        // and the history says so.
        let (session, _) = handle("`foo bar");
        assert_eq!(session.state.search.as_deref(), Some("foo bar"));
        assert_eq!(session.history.frames()[0].user_input, "search 'foo bar'");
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
        assert_eq!(session.history.frames()[0].user_input, "search warn");
    }

    #[test]
    fn a_command_which_changes_nothing_is_left_out_of_the_history() {
        // `exit`, `help` and the side bars leave the session showing what it
        // was showing, so there is nothing to walk back to -- a frame for one
        // of them would be a step which undid nothing.
        for line in ["exit", "help", "history", "show"] {
            let (session, _) = handle(line);
            assert!(session.history.frames().is_empty(), "`{line}`");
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
        assert_eq!(session.history.frames().len(), 2);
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
        assert!(session.entry_zero.is_none());

        // And a step further is a key with nothing to do, rather than one
        // which drops back into the frames.
        session.history_next(&view);
        assert_eq!(session.state.search.as_deref(), Some("two"));
        assert_eq!(session.history.indicator(), None);
    }

    #[test]
    fn a_line_which_does_not_run_leaves_the_history_as_it_was() {
        // The bug this is here for: the frame was pushed before the line ran
        // and taken away again when it failed -- but pushing one throws away
        // the frames in front of a walk, and popping it does not bring them
        // back. A mistyped line while looking back through the history took
        // the newest end of the session with it: a frame and the state the
        // walk had started from, neither of which the line had any business
        // touching.
        let mut session = session();
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);
        session.history_prev(&view);

        // `sort` with no such column: a line which parses, runs, and fails.
        session.handle_input("sort nonesuch", &view);

        // The walk is over, as it is after any line which does not run, and
        // what it ends on is the state it began from -- which is still there.
        assert_eq!(session.history.indicator(), None);
        assert!(session.entry_zero.is_none());
        assert_eq!(session.state.search.as_deref(), Some("two"));
        // And both frames are still behind it, to be walked again.
        assert_eq!(session.history.frames().len(), 2);
        session.history_prev(&view);
        assert_eq!(session.state.search.as_deref(), Some("one"));
        session.history_prev(&view);
        assert_eq!(session.state.search, None);
    }

    #[test]
    fn a_side_bar_outlives_a_line_which_did_not_run() {
        // The view state is handed to the command, so a command which fails
        // takes it down with it -- side bar and all, though the side bar is
        // the session's and has nothing to do with the line. A line turned
        // down before it reaches a command has always left it alone, so the
        // two have to agree.
        let mut session = session();
        let view = Recorder::default();
        session.show_sidebar(
            Box::new(Sidebar {
                name: "first",
                on_press: None,
            }),
            &view,
        );

        // Turned down by the parser, and then by the command itself.
        session.handle_input("filter ((", &view);
        assert_eq!(
            session.view_state.side_bar.as_ref().map(|s| s.title()),
            Some("first".to_owned())
        );
        session.handle_input("sort nonesuch", &view);
        assert_eq!(
            session.view_state.side_bar.as_ref().map(|s| s.title()),
            Some("first".to_owned())
        );
    }

    #[test]
    fn a_line_which_runs_leaves_the_side_bar_alone() {
        // Taken out of the view state the command is handed and put back
        // after it, so a command with nothing to say about the side bar must
        // not be the one which closes it -- while one which puts up a side bar
        // of its own is still the one which is shown.
        let mut session = session();
        let view = Recorder::default();
        session.show_sidebar(
            Box::new(Sidebar {
                name: "first",
                on_press: None,
            }),
            &view,
        );

        session.handle_input("search one", &view);
        assert_eq!(
            session.view_state.side_bar.as_ref().map(|s| s.title()),
            Some("first".to_owned())
        );

        session.handle_input("history", &view);
        assert_eq!(
            session.view_state.side_bar.as_ref().map(|s| s.title()),
            Some("History".to_owned())
        );
    }

    /// The file is written as the session changes rather than on the way out,
    /// so a session which never exits cleanly still has its work in it.
    #[test]
    fn a_command_writes_the_state_and_the_history() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();

        assert!(!path.exists(), "nothing is written before anything happens");

        session.handle_input("search one", &view);
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search.as_deref(), Some("one"));
        // The frame the line ran from, which is the state the session started
        // in -- not the one the line left behind.
        assert_eq!(file.history.frames().len(), 1);
        assert_eq!(file.history.frames()[0].snapshot.state.search, None);
        assert_eq!(file.history.frames()[0].user_input, "search one");

        session.handle_input("search two", &view);
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search.as_deref(), Some("two"));
        assert_eq!(file.history.frames().len(), 2);
    }

    /// A walk through the history is a look back, not a move: what is on the
    /// screen while it goes on is a frame, and already in the file as one. The
    /// state written beside the frames is the one the walk started from, so
    /// that a session read back is where it was left and not where it was
    /// looking.
    #[test]
    fn a_walk_through_the_history_writes_entry_zero() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);

        session.history_prev(&view);
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search.as_deref(), Some("two"));
        // The walk is part of the history, so where it has got to is written
        // even though the state is not.
        assert_eq!(file.history.current_index(), Some(1));

        // And putting the walk back leaves the same state with no walk.
        session.history_reset(&view);
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search.as_deref(), Some("two"));
        assert_eq!(file.history.current_index(), None);
    }

    /// A line which does not run is not a change, so there is nothing to
    /// write: no frame is pushed until the line has run.
    #[test]
    fn a_failed_command_leaves_the_file_as_it_was() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();
        session.handle_input("search one", &view);

        // Two terms where one was expected: the line names a command, which
        // fails when it runs.
        session.handle_input("search two three", &view);
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search.as_deref(), Some("one"));
        assert_eq!(file.history.frames().len(), 1);
    }

    /// A file which cannot be written is not the end of the session, so the
    /// session carries on and the status bar says what happened -- in the
    /// words of someone in the middle of working, which is what the reader is
    /// doing, rather than the words a startup failure is printed in.
    #[test]
    fn a_session_which_cannot_be_saved_says_so_and_carries_on() {
        let dir = crate::TempDir::new();
        // A directory where the session file should be: nothing else fails a
        // write as reliably on every platform the tests run on.
        let path = dir.path("session.json");
        std::fs::create_dir(&path).unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), Some(path.clone()));

        session.handle_input("search one", &Recorder::default());

        let StatusMessage::Error(message) = &session.view_state.status.message else {
            panic!(
                "nothing said about it: {:?}",
                session.view_state.status.message
            );
        };
        assert!(
            message.starts_with("This session could not be saved"),
            "the message says what it is about before saying what went wrong: {message}"
        );
        assert!(
            message.contains(&path.display().to_string()),
            "the message names the file: {message}"
        );
        // And the command it was saving after still ran.
        assert_eq!(session.state.search.as_deref(), Some("one"));
    }

    /// `clear` throws away everything the file holds, so the file goes
    /// somewhere first -- and the user is told where, since a backup nobody
    /// knows about is no better than none.
    #[test]
    fn clear_backs_the_file_up_and_says_where() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();
        session.handle_input("search one", &view);

        session.handle_input("clear", &view);

        let backup = dir.path("session.json.bak");
        assert!(backup.exists(), "the old session is kept");
        assert_eq!(saved(&backup).snapshot.state.search.as_deref(), Some("one"));

        // And the new file is the cleared session.
        let file = saved(&path);
        assert_eq!(file.snapshot.state.search, None);
        assert!(file.history.frames().is_empty());

        let StatusMessage::Text(message) = &session.view_state.status.message else {
            panic!(
                "no message about the backup: {:?}",
                session.view_state.status.message
            );
        };
        assert!(
            message.contains(&backup.display().to_string()),
            "the message names the backup: {message}"
        );
    }

    /// The second backup must not be written over the first: the first is the
    /// one holding the work, since each `clear` starts again from nothing.
    #[test]
    fn a_second_clear_is_backed_up_beside_the_first() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();
        session.handle_input("search one", &view);
        session.handle_input("clear", &view);
        session.handle_input("search two", &view);
        session.handle_input("clear", &view);

        assert_eq!(
            saved(&dir.path("session.json.bak"))
                .snapshot
                .state
                .search
                .as_deref(),
            Some("one")
        );
        assert_eq!(
            saved(&dir.path("session.json.bak.1"))
                .snapshot
                .state
                .search
                .as_deref(),
            Some("two")
        );
        assert_eq!(saved(&path).snapshot.state.search, None);
    }

    /// Clearing a session which has never been saved keeps nothing, so it says
    /// nothing: a message naming a file which was not written would be a lie.
    #[test]
    fn clearing_an_unsaved_session_says_nothing_about_a_backup() {
        let dir = crate::TempDir::new();
        let (mut session, path) = saving_session(&dir);
        let view = Recorder::default();

        session.handle_input("clear", &view);

        assert!(!dir.path("session.json.bak").exists());
        assert!(path.exists(), "the cleared session is still written");
        assert_eq!(session.view_state.status.message, StatusMessage::None);
    }

    /// The options a session starts from. Nothing is saved back: a test
    /// which has written a session file is looking at what comes out of it,
    /// not at it being written over.
    fn opts(session_file: Option<PathBuf>, input_files: Vec<PathBuf>) -> Options {
        Options {
            input_files,
            cmd_line: None,
            working_dir: None,
            session_file,
            persist: false,
            watch: false,
        }
    }

    /// The session [`Session::init`] starts.
    fn started(opts: Options) -> Session {
        let (session, _) = Session::init(opts);
        into_session(session)
    }

    /// The same, for the tests which say where the session file is rather
    /// than leaving it to the options -- see [`Session::init_from`].
    fn started_from(opts: Options, session_file: (PathBuf, bool)) -> Session {
        let (session, _) = Session::init_from(opts, session_file);
        into_session(session)
    }

    /// The session out from behind its lock, once the view holding the other
    /// handle on it has gone.
    fn into_session(session: Arc<Mutex<Session>>) -> Session {
        Mutex::into_inner(Arc::into_inner(session).unwrap()).unwrap()
    }

    /// Put a session file where a test can start from it.
    fn save(path: &Path, state: State, input: InputSource, lines: &[&str]) {
        let mut history = History::new(input);
        for line in lines {
            history.push_frame(snapshot(State::default()), (*line).to_owned());
        }
        persist::write(
            path,
            &SessionFileRef {
                state: &state,
                view_state: &PersistedViewState::default(),
                history: &history,
            },
        )
        .unwrap();
    }

    #[test]
    fn a_saved_session_is_started_from_where_it_was_left() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let state = State {
            search: Some("one".to_owned()),
            ..State::default()
        };
        save(&path, state, InputSource::None, &["search one"]);

        let session = started(opts(Some(path), Vec::new()));
        assert_eq!(session.state.search.as_deref(), Some("one"));
        assert_eq!(session.history.frames().len(), 1);
        // And what is drawn is the restored state rather than the one the
        // session was built with a moment ago.
        assert!(
            session
                .view_state
                .status
                .summary()
                .contains(&session.state.summary()),
            "the status bar says what was restored: {}",
            session.view_state.status.summary()
        );
    }

    /// The file is the user's to know about: one they named and which is not
    /// there is a mistake worth telling them about, and the status bar is the
    /// only place left to tell them -- the TUI is about to take the terminal.
    #[test]
    fn a_named_session_file_which_cannot_be_read_is_reported() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        std::fs::write(&path, "not a session").unwrap();

        let session = started(opts(Some(path.clone()), Vec::new()));
        let StatusMessage::Error(message) = &session.view_state.status.message else {
            panic!(
                "nothing said about it: {:?}",
                session.view_state.status.message
            );
        };
        assert!(
            message.contains(&path.display().to_string()),
            "the message names the file: {message}"
        );
        // And the session is the one it would have been without the file.
        assert_eq!(session.state, State::default());
        assert!(session.history.frames().is_empty());
    }

    /// The default name is a guess at what might be lying in the working
    /// directory. A guess which comes to nothing is how most sessions start,
    /// so it is not something to say anything about.
    #[test]
    fn a_missing_session_file_nobody_named_is_not_reported() {
        let dir = crate::TempDir::new();
        // The guessed name, in a directory with nothing in it: the options
        // hold no session file, and the working directory the guess would
        // otherwise point at may well hold a session of the user's own.
        let session = started_from(
            opts(None, Vec::new()),
            (dir.path(crate::DEFAULT_SESSION_FILE), false),
        );
        assert_eq!(session.state, State::default());
        assert!(matches!(
            session.view_state.status.message,
            StatusMessage::Init
        ));
        drop(dir);
    }

    /// What is in the file is somebody's, and the first line run would save
    /// over it.
    #[test]
    fn an_unreadable_session_file_nobody_named_is_moved_aside_before_it_is_saved_over() {
        let dir = crate::TempDir::new();
        let path = dir.write(crate::DEFAULT_SESSION_FILE, "not a session");
        let options = |persist| Options {
            persist,
            ..opts(None, Vec::new())
        };

        // Nothing is going to be written, so the guess came to nothing.
        let session = started_from(options(false), (path.clone(), false));
        assert_eq!(session.view_state.status.message, StatusMessage::Init);
        assert!(path.exists());

        let mut session = started_from(options(true), (path.clone(), false));
        let backup = dir.path(&format!("{}.bak", crate::DEFAULT_SESSION_FILE));
        assert_eq!(fs::read_to_string(&backup).unwrap(), "not a session");
        let message = session.view_state.status.message.to_string();
        assert!(message.contains(&backup.display().to_string()), "{message}");

        // `opts` guesses the name in the working directory, which is not this
        // one, so the file saved to is put right by hand.
        session.out_file = Some(path.clone());
        session.handle_input("search one", &Recorder::default());
        assert_eq!(saved(&path).snapshot.state.search.as_deref(), Some("one"));
    }

    #[test]
    fn files_which_cannot_all_be_read_still_start_a_session_on_the_rest() {
        let dir = crate::TempDir::new();
        let a = dir.write("a.log", &format!("{}not json\n", log(&["one"])));
        let missing = dir.path("gone.log");

        let session = started(opts(None, vec![a.clone(), missing.clone()]));
        assert_eq!(session.model.event_count(), 1);
        let message = session.view_state.status.message.to_string();
        assert!(
            message.contains(&format!("{}:2:", a.display())),
            "{message}"
        );
        assert!(
            message.contains(&missing.display().to_string()),
            "{message}"
        );
    }

    /// A line naming an input is a line asking to look at that input, so the
    /// saved one is only what to fall back on.
    #[test]
    fn the_input_the_user_named_wins_over_the_saved_one() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let log = dir.path("b.log");
        std::fs::write(&log, "").unwrap();
        // Saved from a file which is not even there: nothing tries to open it.
        save(
            &path,
            State::default(),
            InputSource::Files(vec![dir.path("a.log")]),
            &[],
        );

        let session = started(opts(Some(path), vec![log.clone()]));
        assert_eq!(session.history.input, InputSource::Files(vec![log]));
    }

    #[test]
    fn the_saved_input_is_used_when_the_user_names_none() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let log = dir.path("a.log");
        std::fs::write(&log, "").unwrap();
        save(
            &path,
            State::default(),
            InputSource::Files(vec![log.clone()]),
            &[],
        );

        let session = started(opts(Some(path), Vec::new()));
        assert_eq!(session.history.input, InputSource::Files(vec![log]));
    }

    /// A session file which says to run `touch ran` in `dir`.
    fn saved_command(dir: &crate::TempDir) -> (PathBuf, InputSource) {
        let path = dir.path("session.json");
        let input = InputSource::CommandLine("touch ran".to_owned(), Some(dir.0.clone()));
        save(&path, State::default(), input.clone(), &["search one"]);
        (path, input)
    }

    #[test]
    fn a_saved_command_nobody_named_is_run_only_once_the_user_says_so() {
        let dir = crate::TempDir::new();
        let (path, input) = saved_command(&dir);

        let mut session = started_from(opts(None, Vec::new()), (path, false));
        assert!(session.view_state.confirm_run);
        assert!(session.command.is_none());

        session.answer_run(true);
        assert!(!session.view_state.confirm_run);
        assert!(session.command.is_some());
        assert_eq!(session.history.input, input);
        let message = session.view_state.status.message.to_string();
        assert!(message.starts_with("Running `touch ran`"), "{message}");
    }

    #[test]
    fn a_saved_command_which_is_turned_down_is_kept_for_refresh() {
        let dir = crate::TempDir::new();
        let (path, input) = saved_command(&dir);

        let mut session = started_from(opts(None, Vec::new()), (path.clone(), false));
        session.out_file = Some(path.clone());
        session.answer_run(false);
        assert!(!session.view_state.confirm_run);
        assert!(session.command.is_none());

        // Saving is what would lose the command, were it not still the input.
        session.handle_input("search two", &Recorder::default());
        assert_eq!(saved(&path).history.input, input);
        assert!(session.command.is_none());
        assert!(!dir.path("ran").exists());

        session.handle_input("refresh", &Recorder::default());
        assert!(session.command.is_some());
    }

    #[test]
    fn a_saved_command_which_cannot_be_started_is_reported() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let input = InputSource::CommandLine("true".to_owned(), Some(dir.path("gone")));
        save(&path, State::default(), input, &[]);

        let mut session = started_from(opts(None, Vec::new()), (path, false));
        session.answer_run(true);
        assert!(session.command.is_none());
        assert!(matches!(
            session.view_state.status.message,
            StatusMessage::Error(_)
        ));
    }

    #[test]
    fn a_command_named_at_startup_which_cannot_be_started_is_reported() {
        let dir = crate::TempDir::new();
        let options = Options {
            cmd_line: Some("true".to_owned()),
            working_dir: Some(dir.path("gone")),
            ..opts(None, Vec::new())
        };
        let session = started_from(options, (dir.path("session.json"), false));
        assert!(session.command.is_none());
        let StatusMessage::Error(message) = &session.view_state.status.message else {
            panic!("the failure is in the status bar");
        };
        assert!(
            message.starts_with(&format!(
                "`true` could not be run in `{}`",
                dir.path("gone").display()
            )),
            "{message}"
        );
    }

    #[test]
    fn sort_is_a_frame_only_where_it_sets_the_order() {
        let mut session = session();
        session.handle_input("sort", &Recorder::default());
        assert_eq!(session.history.entry_count(), 0);
        session.handle_input("sort level", &Recorder::default());
        assert_eq!(session.history.entry_count(), 1);
    }

    /// Naming the session file, or a command to run instead of the saved one,
    /// is asking for what it runs.
    #[test]
    fn a_command_the_user_asked_for_is_run_without_confirmation() {
        let dir = crate::TempDir::new();
        let (path, _) = saved_command(&dir);

        let session = started(opts(Some(path.clone()), Vec::new()));
        assert!(!session.view_state.confirm_run);
        assert!(session.command.is_some());

        let options = Options {
            cmd_line: Some("true".to_owned()),
            ..opts(None, Vec::new())
        };
        let session = started_from(options, (path, false));
        assert!(!session.view_state.confirm_run);
        assert!(session.command.is_some());
        assert_eq!(
            session.history.input,
            InputSource::CommandLine("true".to_owned(), None)
        );
    }

    /// A session saved in the middle of a walk is put back in the middle of
    /// it: showing the frame the walk had reached, with entry 0 kept aside to
    /// step forward to. The saved state is entry 0 whatever was on the screen,
    /// so the frame has to be read back out of the history.
    #[test]
    fn a_session_saved_mid_walk_comes_back_mid_walk() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let mut history = History::new(InputSource::None);
        // The state `search one` ran from, which is where the walk is looking.
        history.push_frame(snapshot(State::default()), "search one".to_owned());
        history.prev();
        assert_eq!(history.current_index(), Some(0));
        let state = State {
            search: Some("one".to_owned()),
            ..State::default()
        };
        persist::write(
            &path,
            &SessionFileRef {
                state: &state,
                view_state: &PersistedViewState::default(),
                history: &history,
            },
        )
        .unwrap();

        let mut session = started(opts(Some(path), Vec::new()));
        // On the screen: the frame, not the state saved beside the frames.
        assert_eq!(session.state.search, None);
        assert_eq!(session.history.current_index(), Some(0));
        assert_eq!(session.history_indicator(), Some(("".to_owned(), 1, 1)));

        // And stepping out of the walk lands on entry 0, which is where the
        // session was when it was saved.
        session.history_next(&Recorder::default());
        assert_eq!(session.state, state);
        assert_eq!(session.history.current_index(), None);
        assert!(session.entry_zero.is_none());
    }

    /// A `current` pointing at no frame is a file somebody has edited into
    /// nonsense. There is still a session in it, so it is read as one which is
    /// not being walked rather than turned down.
    #[test]
    fn a_walk_pointing_at_no_frame_is_read_as_no_walk() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        let json = std::fs::read_to_string({
            save(&path, State::default(), InputSource::None, &["search one"]);
            &path
        })
        .unwrap()
        .replace(r#""current":null"#, r#""current":7"#);
        std::fs::write(&path, json).unwrap();

        let session = started(opts(Some(path), Vec::new()));
        assert_eq!(session.history.current_index(), None);
        assert!(session.entry_zero.is_none());
        assert_eq!(session.history.frames().len(), 1);
    }

    /// The file is the user's, and one which could not be read is one nobody
    /// knows the contents of. Writing over it would throw that away -- without
    /// even the backup `clear` takes, since nothing here counts as clearing.
    #[test]
    fn a_session_file_which_could_not_be_read_is_not_written_over() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");
        std::fs::write(&path, "not a session").unwrap();

        let mut session = started(Options {
            persist: true,
            ..opts(Some(path.clone()), Vec::new())
        });
        assert!(session.out_file.is_none());

        // The user is told as much, rather than only that the file could not
        // be read -- read before a line is typed, since running one is what
        // takes the message away.
        let StatusMessage::Error(message) = &session.view_state.status.message else {
            panic!("nothing said about it");
        };
        assert!(
            message.contains("will not be saved"),
            "the message says the session is not being saved: {message}"
        );

        session.handle_input("search one", &Recorder::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not a session");
    }

    /// Naming a file which is not there yet is how a session is started:
    /// there is nothing to read, nothing to complain about, and nothing in
    /// the way of saving to it.
    #[test]
    fn a_named_session_file_which_is_not_there_yet_is_saved_to() {
        let dir = crate::TempDir::new();
        let path = dir.path("session.json");

        let mut session = started(Options {
            persist: true,
            ..opts(Some(path.clone()), Vec::new())
        });
        assert_eq!(session.out_file, Some(path.clone()));
        assert!(matches!(
            session.view_state.status.message,
            StatusMessage::Init
        ));

        session.handle_input("search one", &Recorder::default());
        assert_eq!(saved(&path).snapshot.state.search.as_deref(), Some("one"));
    }

    /// A state filtered by `filter` and requiring `columns`.
    fn filtered_state(filter: Option<Predicate>, columns: &[Column]) -> State {
        State {
            filter,
            sort_filters: columns.to_vec(),
            ..State::default()
        }
    }

    #[test]
    fn the_summary_says_the_two_halves_of_the_filter_as_one() {
        // A required column is a filter to whoever is reading the status bar
        // -- where it came from is not the question the line answers -- so it
        // is written into the same list.
        let level = Predicate::binary(
            Predicate::column(Column::Level),
            crate::cmd::args::Symbol::Gte,
            Predicate::Atom(crate::cmd::predicate::Atom::Number(3.0.into())),
        );

        assert_eq!(
            filtered_state(None, &[Column::Span]).summary(),
            "Filter: span"
        );
        assert_eq!(
            filtered_state(Some(level.clone()), &[Column::Span]).summary(),
            "Filter: (level >= 3) & span"
        );
        assert_eq!(
            filtered_state(None, &[Column::Span, Column::Target]).summary(),
            "Filter: span & target"
        );
        // And a state with neither half still says there is no filter.
        assert_eq!(filtered_state(None, &[]).summary(), "Showing all events");
        assert_eq!(
            filtered_state(Some(level), &[]).summary(),
            "Filter: level >= 3"
        );
    }

    #[test]
    fn a_required_column_is_reported_beside_a_search_as_a_filter_is() {
        let state = State {
            search: Some("boom".to_owned()),
            ..filtered_state(None, &[Column::Span])
        };
        assert_eq!(state.summary(), "Search: \"boom\"; filter: span");
    }

    /// A file nobody named is a guess, and a guess which came to nothing is
    /// not a reason to leave the session unsaved: there is nothing there to
    /// write over.
    #[test]
    fn a_session_file_nobody_named_is_still_written_to() {
        let session = started(Options {
            persist: true,
            ..opts(None, Vec::new())
        });
        assert!(session.out_file.is_some());
    }

    /// A log of one event per message, for `open` to read.
    fn log(messages: &[&str]) -> String {
        messages
            .iter()
            .map(|m| format!("{{\"level\":\"INFO\",\"fields\":{{\"message\":\"{m}\"}}}}\n"))
            .collect()
    }

    /// A path as `open` and `close` have to be given it: quoted, since a `/`
    /// does not parse bare.
    fn quoted(path: &Path) -> String {
        format!("'{}'", path.display())
    }

    #[test]
    fn open_reads_the_files_into_the_session() {
        let dir = crate::TempDir::new();
        let (a, b) = (dir.path("a.log"), dir.path("b.log"));
        fs::write(&a, log(&["one"])).unwrap();
        fs::write(&b, log(&["two", "three"])).unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Recorder::default();

        session.handle_input(&format!("open {}", quoted(&a)), &view);
        assert_eq!(session.model.event_count(), 1);
        session.handle_input(&format!("open {}", quoted(&b)), &view);
        assert_eq!(session.model.event_count(), 3);
        assert_eq!(rows(&session), 3, "the new events are drawn");

        // The input is what the status bar names and what the session file is
        // saved with, so both of them move with it.
        let files = InputSource::Files(vec![a, b.clone()]);
        assert_eq!(session.history.input, files);
        assert_eq!(session.view_state.status.input(), files.to_string());
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Text(format!("Opened {}", b.display()))
        );
        // Neither is something to walk back to.
        assert!(session.history.frames().is_empty());
    }

    #[test]
    fn close_takes_the_files_events_out_of_the_session() {
        let dir = crate::TempDir::new();
        let (a, b) = (dir.path("a.log"), dir.path("b.log"));
        fs::write(&a, log(&["one"])).unwrap();
        fs::write(&b, log(&["two", "three"])).unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Recorder::default();
        session.handle_input(&format!("open {} {}", quoted(&a), quoted(&b)), &view);

        session.handle_input(&format!("close {}", quoted(&b)), &view);
        assert_eq!(session.model.event_count(), 1);
        assert_eq!(session.history.input, InputSource::Files(vec![a]));

        session.handle_input("close all", &view);
        assert_eq!(session.model.event_count(), 0);
        assert_eq!(session.history.input, InputSource::None);
        // An empty model draws nothing rather than an empty table, so what
        // the command said is left standing rather than replaced by "no
        // events found".
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Text(format!("Closed {}", dir.path("a.log").display()))
        );
    }

    #[test]
    fn a_line_which_closes_nothing_leaves_the_input_alone() {
        let dir = crate::TempDir::new();
        let a = dir.path("a.log");
        fs::write(&a, log(&["one"])).unwrap();
        let mut session = Session::new(InputSource::Files(vec![a.clone()]), Model::new(), None);
        let view = Recorder::default();

        session.handle_input("close b.log", &view);
        assert_eq!(
            session.view_state.status.message,
            StatusMessage::Error("`b.log` is not open".to_owned())
        );
        assert_eq!(session.history.input, InputSource::Files(vec![a]));
    }

    #[test]
    fn open_stops_reading_a_command_line() {
        let dir = crate::TempDir::new();
        let a = dir.path("a.log");
        fs::write(&a, log(&["one"])).unwrap();
        let mut session = Session::new(
            InputSource::CommandLine("cargo run".to_owned(), None),
            model_of(&["from the command"]),
            None,
        );
        let view = Recorder::default();

        session.handle_input(&format!("open {}", quoted(&a)), &view);
        // The command's events go with it: the model is the files' alone.
        assert_eq!(session.model.event_count(), 1);
        assert_eq!(session.history.input, InputSource::Files(vec![a]));
    }

    #[test]
    fn a_command_line_named_at_startup_is_kept_running() {
        // As one started by `run`: letting go of it would kill it, and the
        // user asked for it to be run.
        let opts = Options {
            cmd_line: Some("sleep 5".to_owned()),
            ..opts(None, Vec::new())
        };
        let dir = crate::TempDir::new();
        let session = started_from(opts, (dir.path("none.json"), false));

        let command = session.command.as_ref().unwrap();
        assert_eq!(
            session.view_state.status.message(),
            format!("Running `sleep 5` (pid {})", command.pid())
        );
    }

    #[test]
    fn events_a_command_prints_after_it_starts_are_read_in() {
        // The first look is made as the command starts, before it has printed
        // anything; the rest come in as the view is woken.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Recorder::default();
        let dir = crate::TempDir::new();
        let log = dir.write("a.log", &log(&["late"]));
        session.handle_input(
            &format!("run \"sleep 0.2; cat '{}'\"", log.display()),
            &view,
        );
        assert_eq!(session.model.event_count(), 0);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !session.read_command() {
            assert!(
                std::time::Instant::now() < deadline,
                "the event was not read"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(session.model.event_count(), 1);
        // Nothing more to take in, so nothing moved.
        assert!(!session.read_command());
    }

    #[test]
    fn a_command_run_is_kept_until_the_input_is_switched_again() {
        // Dropping the input is what kills the command, so it has to be held
        // for as long as it is the input -- and let go of once it is not.
        let dir = crate::TempDir::new();
        let a = dir.path("a.log");
        fs::write(&a, log(&["one"])).unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Recorder::default();

        session.handle_input("run sleep 5", &view);
        assert!(session.command.is_some());
        assert_eq!(
            session.history.input,
            InputSource::CommandLine("sleep 5".to_owned(), None)
        );

        session.handle_input(&format!("open {}", quoted(&a)), &view);
        assert!(session.command.is_none());
        assert_eq!(session.model.event_count(), 1);
    }

    #[test]
    fn a_line_in_an_opened_file_which_is_no_event_is_reported() {
        // The file is there, so it is opened; what is wrong inside it is said
        // in the status bar, as a reread says it, and the rest of it is read.
        let dir = crate::TempDir::new();
        let a = dir.path("a.log");
        fs::write(&a, format!("{}not json\n", log(&["one"]))).unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), None);

        session.handle_input(&format!("open {}", quoted(&a)), &Recorder::default());
        assert_eq!(session.model.event_count(), 1);
        let StatusMessage::Error(message) = &session.view_state.status.message else {
            panic!("{:?}", session.view_state.status.message);
        };
        assert!(message.contains(":2:"), "{message}");
    }

    #[test]
    fn the_input_a_session_was_switched_to_is_saved() {
        let dir = crate::TempDir::new();
        let a = dir.path("a.log");
        fs::write(&a, log(&["one"])).unwrap();
        let (mut session, path) = saving_session(&dir);

        session.handle_input(&format!("open {}", quoted(&a)), &Recorder::default());
        assert_eq!(saved(&path).history.input, InputSource::Files(vec![a]));
    }

    #[test]
    fn close_is_completed_with_the_files_the_session_has_open() {
        let mut session = Session::new(
            InputSource::Files(vec![PathBuf::from("a.log"), PathBuf::from("b.log")]),
            Model::new(),
            None,
        );
        assert_eq!(
            session.complete("close a").suggestions(),
            ["close a", "close a.log ", "close all "]
        );
    }

    #[test]
    fn a_finished_command_word_completes_the_arguments_of_the_command_it_runs() {
        // `h` runs `help`, though it starts `history` and `highlight` too: once
        // the line has gone past it, it is `help`'s argument being typed.
        let mut session = session();
        assert_eq!(
            session.complete("h sea").suggestions(),
            ["h sea", "h search "]
        );
        // A word which runs nothing -- `clear` has to be typed in full -- is
        // offered the names it could be finished as, rather than having
        // arguments completed for a line which would not run.
        assert_eq!(
            session.complete("cle x").suggestions(),
            ["cle x", "clear x"]
        );
    }

    /// A [`ViewWaker`] for a session which is watched, which nothing here
    /// needs to hear from.
    struct Deaf;

    impl ViewWaker for Deaf {
        fn wake(&self) {}
    }

    /// Wait for `done` to come true, and say whether it did. The watch is on
    /// the operating system's schedule rather than ours.
    fn eventually(done: impl Fn() -> bool) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        done()
    }

    /// A view which can be woken, and keeps whether it was told of a watch.
    #[derive(Default)]
    struct Watching(std::cell::Cell<bool>);

    impl View for Watching {
        fn invalidate(&self, state: &ViewState) {
            self.0.set(state.status.watching);
        }

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn waker(&self) -> Option<Arc<dyn ViewWaker>> {
            Some(Arc::new(Deaf))
        }
    }

    #[test]
    fn a_change_made_between_the_first_read_and_the_reloader_starting_is_read() {
        let dir = crate::TempDir::new();
        let a = dir.write("a.log", &log(&["one"]));
        let (session, watched) = Session::init_from(
            Options {
                watch: true,
                ..opts(None, vec![a.clone()])
            },
            (dir.path("session.json"), false),
        );
        fs::write(&a, log(&["one", "two"])).unwrap();

        let view = Watching::default();
        start_reloader(&session, &view, watched);
        assert!(view.0.get(), "the view is told the files are watched");
        assert!(eventually(
            || session.lock().unwrap().model.event_count() == 2
        ));
    }

    #[test]
    fn a_new_model_lets_go_of_the_rows_unsquashed_in_the_old_one() {
        let mut session = session();
        let squashed = || {
            let mut state = State::default();
            state.squash.unsquashed = vec![CurrentSelection::Event(EventId::from_index(7))];
            state
        };
        session.state = squashed();
        session.entry_zero = Some(snapshot(squashed()));
        session
            .history
            .push_frame(snapshot(squashed()), String::new());

        session.switch_input(InputSource::None);
        assert!(session.state.squash.unsquashed.is_empty());
        let zero = &session.entry_zero.as_ref().unwrap().state;
        assert!(zero.squash.unsquashed.is_empty());
        let frame = &session.history.frames()[0].snapshot.state;
        assert!(frame.squash.unsquashed.is_empty());
    }

    #[test]
    fn the_files_open_switches_to_are_watched_and_the_ones_it_left_are_not() {
        let dir = crate::TempDir::new();
        let (a, b) = (dir.path("a.log"), dir.path("b.log"));
        fs::write(&a, log(&["one"])).unwrap();
        fs::write(&b, log(&["two"])).unwrap();
        // Started on a command line, which is not watched, as `run_tui`
        // would start it with the watch on.
        let session = Arc::new(Mutex::new(Session::new(
            InputSource::CommandLine("cargo run".to_owned(), None),
            Model::new(),
            None,
        )));
        session.lock().unwrap().reloader =
            Some(Reloader::new(Arc::downgrade(&session), Arc::new(Deaf)));
        let events = || session.lock().unwrap().model.event_count();

        session
            .lock()
            .unwrap()
            .handle_input(&format!("open {}", quoted(&a)), &Recorder::default());
        assert!(session.lock().unwrap().view_state.status.watching);
        fs::write(&a, log(&["one", "more"])).unwrap();
        assert!(eventually(|| events() == 2), "the opened file is watched");

        // Switched from `a` to `b`: a change to `a` is a change to a file the
        // session no longer reads, and must not bring its events back.
        session
            .lock()
            .unwrap()
            .handle_input(&format!("open {}", quoted(&b)), &Recorder::default());
        session
            .lock()
            .unwrap()
            .handle_input(&format!("close {}", quoted(&a)), &Recorder::default());
        assert_eq!(events(), 1);
        fs::write(&a, log(&["one", "more", "again"])).unwrap();
        fs::write(&b, log(&["two", "more"])).unwrap();
        assert!(
            eventually(|| events() == 2),
            "the file left open is watched"
        );
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert_eq!(events(), 2, "the closed file is not read again");

        // Nothing open is nothing to watch.
        session
            .lock()
            .unwrap()
            .handle_input("close all", &Recorder::default());
        assert!(!session.lock().unwrap().view_state.status.watching);
    }
}
