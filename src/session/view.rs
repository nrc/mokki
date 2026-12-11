use std::{fmt, ops::Range, sync::Arc};

use serde::{Deserialize, Serialize};

use crate::{
    Error,
    data::{
        display::{self, Cache},
        model::Model,
    },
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
    /// Whether a side bar which wants the focus has been shown since the view
    /// last asked; see [`SidebarController::takes_focus`].
    ///
    /// The view moves the focus onto a side bar as it opens -- it is what the
    /// user asked for, and the keys which read it are its own -- and it has to
    /// be told once rather than on every frame, so asking takes the flag; see
    /// [`Session::take_sidebar_opened`](crate::session::Session::take_sidebar_opened).
    pub(crate) sidebar_opened: bool,
    /// Whether a side bar has been shown since the view last asked, whether
    /// or not it takes the focus: the view starts a new one at the top of its
    /// text, or the end, rather than where the last one was scrolled to; see
    /// [`Session::take_sidebar_new`](crate::session::Session::take_sidebar_new).
    pub(crate) sidebar_new: bool,
    /// Whether a line has asked for the focus to go to the main panel since
    /// the view last asked: `view` changes what the main panel is, and its
    /// keys are what move through it; see
    /// [`Session::take_main_focused`](crate::session::Session::take_main_focused).
    pub(crate) main_focused: bool,
    /// The command whose side bar is not to be put back, if it is the one
    /// taken out while a line runs; see [`ViewState::close_sidebar_of`].
    close_sidebar_of: Option<&'static str>,
    shown_init_sidebar_msg: bool,
    pub terminate: bool,
    /// Moved each time the content is replaced other than by more of the
    /// input arriving: the view sizes the main panel's columns when this
    /// moves, and holds them as rows arrive under them; see
    /// [`ViewState::set_reloaded_content`].
    pub(crate) layout: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PersistedViewState {
    pub(crate) shown_init_sidebar_msg: bool,
    pub(crate) message: StatusMessage,
}

impl ViewState {
    /// A view state built around what was saved of one, for a new session,
    /// one read back from its file, and one putting itself back after a line
    /// which did not run.
    ///
    /// Takes the state as well as what was rendered from it: the status bar
    /// says what is on the screen, and a session says that from its first
    /// frame -- the state it starts in is as much a state as any a command
    /// leaves behind.
    ///
    /// Everything which is not saved starts again: what is not in the file is
    /// what the session has no memory of, and a side bar is the caller's to
    /// put back if it has one -- see
    /// [`Session::handle_input`](crate::session::Session::handle_input).
    pub(crate) fn from_persisted(
        cache: &mut Cache,
        input: &InputSource,
        model: &Model,
        state: &State,
        view_state: PersistedViewState,
    ) -> Self {
        let content = cache.render(model, state);
        ViewState {
            status: Status::new(input, state, message_for(&content, view_state.message)),
            content,
            shown_init_sidebar_msg: view_state.shown_init_sidebar_msg,
            ..Default::default()
        }
    }

    /// Put a saved view state back into this one, keeping everything which is
    /// not saved: the side bar above all, which a walk through the history
    /// moves the screen under rather than closing.
    pub(crate) fn with_persisted(
        &mut self,
        cache: &mut Cache,
        model: &Model,
        state: &State,
        view_state: PersistedViewState,
    ) {
        self.status.update_from_state(state);
        self.content = cache.render(model, state);
        self.layout += 1;
        self.status.message = message_for(&self.content, view_state.message);
        self.input_message = String::new();
        self.shown_init_sidebar_msg = view_state.shown_init_sidebar_msg;
    }

    pub(crate) fn persisted(&self) -> PersistedViewState {
        PersistedViewState {
            shown_init_sidebar_msg: self.shown_init_sidebar_msg,
            message: self.status.message.clone(),
        }
    }

    /// Set what the main panel shows, and say so when it will show nothing.
    ///
    /// A table with no rows is the one thing on the screen which explains
    /// nothing about itself: its headings come from the state rather than
    /// from the events, so drawn over no rows they read as a table whose rows
    /// have yet to arrive. The view draws none of it -- see
    /// `Tui::draw_main` -- which leaves the status bar to say why the panel
    /// is empty.
    pub fn set_content(&mut self, content: display::Data) {
        self.layout += 1;
        self.set_reloaded_content(content);
    }

    /// [`ViewState::set_content`] for the same view of more of the input, as
    /// a watched file or a command's output grows: the columns keep the widths
    /// they had, so that they do not move under the user as rows arrive.
    pub(crate) fn set_reloaded_content(&mut self, content: display::Data) {
        self.status.message = message_for(&content, self.status.message.clone());
        self.content = content;
    }

    pub(crate) fn show_sidebar(&mut self, sidebar: Box<dyn SidebarController>) {
        self.sidebar_opened = sidebar.takes_focus();
        self.sidebar_new = true;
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

    /// Hide the side bar if `command` opened it, for `reset`.
    ///
    /// Asked for rather than done: while a line runs its side bar is taken out
    /// of here, so which one is open is only known once it is put back; see
    /// [`put_back_sidebar`](Self::put_back_sidebar).
    pub(crate) fn close_sidebar_of(&mut self, command: &'static str) {
        self.close_sidebar_of = Some(command);
    }

    /// Put back a side bar which was taken out of here while something ran --
    /// unless that something has shown another side bar or hidden this one,
    /// which is either way the user moving on from it, or has asked for the
    /// side bar of the command which opened this one to close.
    pub(crate) fn put_back_sidebar(&mut self, side_bar: Option<Box<dyn SidebarController>>) {
        let close = self.close_sidebar_of.take();
        if self.side_bar.is_some() || self.sidebar_hidden {
            return;
        }
        match side_bar {
            Some(side_bar) if close == Some(side_bar.command()) => self.sidebar_hidden = true,
            side_bar => self.side_bar = side_bar,
        }
    }
}

/// The message which goes with what is being shown: a command's own answer,
/// unless what it left is an empty table, which has nothing on the screen to
/// explain it; see [`ViewState::set_content`].
///
/// An error is kept even then: the empty table is there to be seen, and the
/// mistake is not unless it is said -- `history 7` over a search which
/// matches nothing is told there is no frame 7.
///
/// So is what `show` says, which is the answer to a question the user asked,
/// and which the empty table explains nothing of, and what a filter says of
/// its `out(..)`, which may well be why the table is empty.
fn message_for(content: &display::Data, message: StatusMessage) -> StatusMessage {
    match (content.is_empty_table(), &message) {
        (true, StatusMessage::Error(_) | StatusMessage::Show(_) | StatusMessage::Explain(_))
        | (false, _) => message,
        (true, _) => StatusMessage::NoEvents,
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Status {
    source: InputSource,
    /// Whether the input is being reread as it changes, which the bar says.
    ///
    /// The session's to keep up to date rather than the view's: an input
    /// switched by `open` or `close` can start or stop being watched.
    pub(crate) watching: bool,
    summary: String,
    pub(crate) message: StatusMessage,
}

impl Status {
    /// The bar as it reads for a state: what the session is showing, under the
    /// input it is showing it from.
    fn new(input: &InputSource, state: &State, message: StatusMessage) -> Status {
        Status {
            source: input.clone(),
            watching: false,
            summary: state.summary(),
            message,
        }
    }

    /// What the session is showing, which is the bar's first line.
    pub fn summary(&self) -> &str {
        &self.summary
    }

    /// What is being read, which is the bar's second line -- bare, without
    /// whatever the view puts around it.
    pub fn input(&self) -> String {
        self.source.to_string()
    }

    pub(crate) fn set_source(&mut self, source: InputSource) {
        self.source = source;
    }

    /// What the session has to say for itself, which is the bar's third line.
    pub fn message(&self) -> String {
        self.message.to_string()
    }

    pub fn set_message(&mut self, msg: String) {
        self.message = StatusMessage::Text(msg);
    }

    /// Say what part of the state is, for `show`; see [`StatusMessage::Show`].
    pub(crate) fn set_shown(&mut self, msg: String) {
        self.message = StatusMessage::Show(msg);
    }

    /// Say what a filter's `out(..)` found; see [`StatusMessage::Explain`].
    pub(crate) fn set_explained(&mut self, msg: String) {
        self.message = StatusMessage::Explain(msg);
    }

    /// What goes on the end of the message when it is too wide for the bar
    /// and is cut short, or `None` for a message the bar's edge clips.
    pub fn message_continued(&self) -> Option<&'static str> {
        match self.message {
            StatusMessage::Show(_) => Some(SHOW_CONTINUED),
            _ => None,
        }
    }

    /// Say something has gone wrong, for a command which has run but has a
    /// problem to report rather than failing.
    pub(crate) fn set_error(&mut self, msg: String) {
        self.message = StatusMessage::Error(msg);
    }

    pub(crate) fn update_from_state(&mut self, state: &State) {
        self.summary = state.summary();
    }
}

/// Put after a [`StatusMessage::Show`] which the bar has cut short: `show`
/// with no argument opens a side bar, which wraps rather than cuts.
const SHOW_CONTINUED: &str = " (use `show`)";

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub(crate) enum StatusMessage {
    #[default]
    None,
    Init,
    InitSidebar,
    Text(String),
    /// Part of the state, as `show` puts it. It can be long -- a filter has
    /// no limit -- so a bar too narrow for it cuts it short and says where the
    /// whole of it is; see [`Status::message_continued`].
    Show(String),
    /// What the `out(..)` of a filter picked out of the events.
    Explain(String),
    Error(String),
    /// Every event was filtered out.
    NoEvents,
    /// The input changed on disk and was re-read again.
    Reloaded {
        added: usize,
        total: usize,
    },
}

impl StatusMessage {
    pub fn is_err(&self) -> bool {
        matches!(self, StatusMessage::Error(_))
    }
}

impl fmt::Display for StatusMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StatusMessage::None => Ok(()),
            StatusMessage::Init => {
                write!(f, "Type `h` for help with commands, <ctrl> + `c` to exit")
            }
            StatusMessage::InitSidebar => write!(f, "<esc> to hide side bar"),
            StatusMessage::Text(s) | StatusMessage::Show(s) | StatusMessage::Explain(s) => {
                f.write_str(s)
            }
            StatusMessage::Error(s) => write!(f, "** Error: {s} **"),
            StatusMessage::NoEvents => write!(f, "No events found"),
            // The input was fully re-read.
            StatusMessage::Reloaded { added: 0, total } => {
                write!(f, "Input reloaded ({total} events)")
            }
            // The input was appended to.
            StatusMessage::Reloaded { added: 1, .. } => write!(f, "Input reloaded (1 new event)"),
            StatusMessage::Reloaded { added, .. } => {
                write!(f, "Input reloaded ({added} new events)")
            }
        }
    }
}

/// What the view does with a side bar's line which is too wide for the panel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SidebarOverflow {
    /// Wrap it, with the rest of it indented by `indent` columns under the
    /// line it carries on.
    Wrap { indent: usize },
    /// Cut it short, ending it with `...` in place of what was dropped. For a
    /// side bar whose lines are a list, where a line wrapped onto the next
    /// would read as an entry of its own.
    Truncate,
}

impl SidebarOverflow {
    /// The indent most side bars want on a wrapped line's continuations:
    /// enough to set one apart from the start of a line, and no more.
    pub const INDENT: usize = 2;

    /// Wrapping with the usual [`INDENT`](Self::INDENT).
    pub const WRAP: SidebarOverflow = SidebarOverflow::Wrap {
        indent: Self::INDENT,
    };
}

/// Where a line of a side bar which is cut short ([`SidebarOverflow::Truncate`])
/// may be broken instead, when it is too wide for the panel: a list entry made
/// of several items, which must each stay whole.
#[derive(Debug, Clone, PartialEq)]
pub struct Breaks {
    /// Which line, counted from the start of the text.
    pub line: usize,
    /// The columns of the line a continuation may start at, in order. Spaces
    /// left at the end of the row before are dropped.
    pub at: Vec<usize>,
    /// What each continuation starts with, so that it reads as part of the
    /// line above -- the tree the line hangs from, carried on down.
    pub prefix: String,
}

/// The row of a side bar's text which is shown as selected.
///
/// The columns are a range of the line as [`SidebarController::display`] wrote
/// it, so a side bar picks out part of a line -- the history highlights an
/// entry's number and leaves the command beside it alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Selection {
    /// Which line, counted from the start of the text.
    pub line: usize,
    /// The columns of it drawn highlighted, as a half-open range.
    pub columns: Range<usize>,
}

/// Whatever displays a [`Session`] and takes the user's input for it.
///
/// A view is constructed around the session it will drive, which it is given as
/// an `Arc<Mutex<..>>` rather than a borrow: it holds the session for as long as
/// it runs, and everything it does to it needs `&mut`.
pub trait View {
    /// Tell the view that the state it is drawing has changed.
    fn invalidate(&self, state: &ViewState);

    /// A handle this view can be woken through from another thread, or `None`
    /// for one which cannot be.
    ///
    /// [`invalidate`](View::invalidate) is no use from off the view's own
    /// thread -- a `Tui` is full of `Cell`s and is not `Sync` -- so a view
    /// which something else drives hands out one of these instead. It says
    /// only "the session has moved, come and look"; the looking is done on the
    /// view's own thread, where it can reach its own state.
    ///
    /// A `None` here is what stops the reloader thread being started at all,
    /// so a view which cannot be woken is not left with a session changing
    /// underneath it unseen.
    fn waker(&self) -> Option<Arc<dyn ViewWaker>> {
        None
    }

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
    fn scroll_sidebar(&self, by: Scroll) {
        let _ = by;
    }

    /// Set which row of the side bar is drawn as selected, and kept in view;
    /// `None` for a side bar which has nothing selected.
    ///
    /// Pushed to the view by a [`SidebarController`] as it refreshes or as a
    /// key moves the selection, rather than asked for while drawing: the
    /// selection is the controller's, and the view only has to know where it
    /// is now.
    ///
    /// Takes `&self` for the same reason [`View::scroll_sidebar`] does, and
    /// does nothing by default.
    fn set_sidebar_selection(&self, selection: Option<Selection>) {
        let _ = selection;
    }

    /// How many rows the side panel has for its text, for a controller moving
    /// its selection by a page: only the view knows, as with
    /// [`View::scroll_sidebar`].
    ///
    /// 0 by default, for the views with nowhere to show a side bar, where
    /// [`Scroll::step`] still moves a page by one line.
    fn sidebar_height(&self) -> usize {
        0
    }
}

/// What [`View::waker`] hands out: a poke, from any thread, saying the session
/// has changed.
///
/// Deliberately says nothing about what changed. Whatever moved the session did
/// so with it locked, so the view has only to read it again.
pub trait ViewWaker: Send + Sync {
    fn wake(&self);
}

/// One step of a panel's scroll, in the units the view moves it by: the main
/// panel's under its own keys, and the side bar's when its controller asks.
///
/// A page is however much the view has room for, which the controller asking
/// for one does not know.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scroll {
    Up,
    Down,
    /// A whole panel's worth of rows, so that the row after the last one on
    /// show becomes the first: nothing is stepped over, and nothing is read
    /// twice.
    PageUp,
    PageDown,
    Home,
    End,
}

impl Scroll {
    /// The scroll `key` asks for, or `None` for a key which is not for moving
    /// through a panel.
    pub fn from_key(key: Key) -> Option<Scroll> {
        match key {
            Key::Up => Some(Scroll::Up),
            Key::Down => Some(Scroll::Down),
            Key::PageUp => Some(Scroll::PageUp),
            Key::PageDown => Some(Scroll::PageDown),
            Key::Home => Some(Scroll::Home),
            Key::End => Some(Scroll::End),
            _ => None,
        }
    }

    /// The entry a selection on entry `at` moves to, of `count` entries where
    /// entry `i` starts on line `line(i)`, in a panel `page` lines tall. Both
    /// ends stop rather than wrap round.
    ///
    /// A page is counted in lines rather than entries, since an entry can be
    /// more than one line: a page of entries would move past some unseen. It
    /// goes to the furthest entry starting within a page, but always at least
    /// one entry, so that one taller than the panel cannot stop it.
    pub fn step(
        self,
        at: usize,
        count: usize,
        line: impl Fn(usize) -> usize,
        page: usize,
    ) -> usize {
        if count == 0 {
            return 0;
        }
        let last = count - 1;
        let page = page.max(1);
        match self {
            Scroll::Up => at.saturating_sub(1),
            Scroll::Down => (at + 1).min(last),
            Scroll::PageUp => {
                let to = line(at).saturating_sub(page);
                (0..at)
                    .find(|&i| line(i) >= to)
                    .unwrap_or(at.saturating_sub(1))
            }
            Scroll::PageDown => {
                let to = line(at) + page;
                (at + 1..count)
                    .take_while(|&i| line(i) <= to)
                    .last()
                    .unwrap_or((at + 1).min(last))
            }
            Scroll::Home => 0,
            Scroll::End => last,
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    /// The first line of each of four entries, the second of them three lines
    /// tall.
    fn line(i: usize) -> usize {
        [0, 1, 4, 5][i]
    }

    #[test]
    fn a_page_moves_to_the_furthest_entry_starting_within_a_page_of_lines() {
        // By lines rather than entries, since an entry can be more than one
        // line: a page of entries would step over some of them unseen.
        assert_eq!(Scroll::PageDown.step(0, 4, line, 4), 2);
        assert_eq!(Scroll::PageUp.step(3, 4, line, 4), 1);
    }

    #[test]
    fn a_page_moves_at_least_one_entry_past_one_taller_than_the_panel() {
        // Otherwise a page down on the tall entry would never get past it.
        assert_eq!(Scroll::PageDown.step(1, 4, line, 2), 2);
        assert_eq!(Scroll::PageUp.step(2, 4, line, 2), 1);
    }

    #[test]
    fn home_and_end_go_to_the_first_and_last_entries_and_paging_stops_there() {
        assert_eq!(Scroll::Home.step(2, 4, line, 2), 0);
        assert_eq!(Scroll::End.step(1, 4, line, 2), 3);
        assert_eq!(Scroll::PageDown.step(3, 4, line, 2), 3);
        assert_eq!(Scroll::PageUp.step(0, 4, line, 2), 0);
    }

    #[test]
    fn an_empty_list_stays_at_its_start() {
        // There is no line to read for an entry which is not there.
        assert_eq!(Scroll::PageDown.step(0, 0, |_| unreachable!(), 2), 0);
        assert_eq!(Scroll::End.step(0, 0, |_| unreachable!(), 2), 0);
    }
}
