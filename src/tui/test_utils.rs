//! Helpers shared by the TUI's tests.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Position, Rect};
use ratatui::style::Modifier;

use super::Tui;
use super::events::Focus;
use super::screen::{Screen, panel_block};
use crate::data::display::{self, Data, DataKind};
use crate::data::model::Model;
use crate::input::InputSource;
use crate::session::{
    Completion, History, Key, Scroll, Selection, Session, SidebarController, SidebarOverflow,
    State, View,
};

/// A key press with no modifiers.
pub(super) fn press(code: KeyCode) -> Event {
    Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
}
/// The quit key.
pub(super) fn ctrl_c() -> Event {
    Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
}
/// The keys which walk the session's history: the arrows alone are the
/// prompt's own now.
pub(super) fn shift_arrow(up: bool) -> Event {
    let code = if up { KeyCode::Up } else { KeyCode::Down };
    Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT))
}
/// The key which moves the focus one panel clockwise, or back.
pub(super) fn ctrl_tab(clockwise: bool) -> Event {
    let code = if clockwise {
        KeyCode::Tab
    } else {
        KeyCode::BackTab
    };
    Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL))
}
/// A session which has read nothing, as one started with no input files
/// and no command line.
pub(super) fn session() -> Arc<Mutex<Session>> {
    Arc::new(Mutex::new(Session::new(
        InputSource::None,
        Model::new(),
        None,
    )))
}
/// A [`Tui`] over an empty session, and that session, so a test can look at
/// both sides of the seam.
pub(super) fn bound() -> (Tui, Arc<Mutex<Session>>) {
    let session = session();
    (Tui::new(Arc::clone(&session)), session)
}
/// A [`Tui`] over an empty session, for the tests which never look at it.
pub(super) fn tui() -> Tui {
    bound().0
}
/// A side bar with a fixed title and contents, so that a test can see one
/// drawn.
///
/// It scrolls on the same keys the real ones do -- the panel's scrolling
/// is the view's, but it only happens because a controller asks for it --
/// and keeps every press it is given, so that a test can see which keys
/// reached it.
pub(super) struct FakeSidebar {
    pub(super) title: &'static str,
    pub(super) text: &'static str,
    /// Whether it is a list rather than a page: cut short at the panel's
    /// edge, with a selected row which the panel keeps in the middle, as
    /// the history side bar is. `Some` gives the line the selection is on.
    pub(super) listing: Option<usize>,
    pub(super) keys: Arc<Mutex<Vec<Key>>>,
}
impl FakeSidebar {
    pub(super) fn new(title: &'static str, text: &'static str) -> FakeSidebar {
        FakeSidebar {
            title,
            text,
            listing: None,
            keys: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// The same side bar, fitted into the panel the way a list is, with
    /// the selection on `line`.
    pub(super) fn listing(title: &'static str, text: &'static str, line: usize) -> FakeSidebar {
        FakeSidebar {
            listing: Some(line),
            ..FakeSidebar::new(title, text)
        }
    }
}
impl SidebarController for FakeSidebar {
    fn command(&self) -> &'static str {
        "fake"
    }

    fn overflow(&self) -> SidebarOverflow {
        if self.listing.is_some() {
            SidebarOverflow::Truncate
        } else {
            SidebarOverflow::WRAP
        }
    }

    fn refresh(
        &mut self,
        _model: &crate::data::model::Model,
        _history: &History,
        _newest: &State,
        _shown: &State,
        view: &dyn View,
    ) {
        view.set_sidebar_selection(self.listing.map(|line| Selection {
            line,
            columns: 0..4,
        }));
    }

    fn title(&self) -> String {
        self.title.to_owned()
    }

    fn display(&self) -> String {
        self.text.to_owned()
    }

    fn on_press(&mut self, key: Key, _session: &mut Session, view: &dyn View) {
        self.keys.lock().unwrap().push(key);
        let by = match key {
            Key::Up => Scroll::Up,
            Key::Down => Scroll::Down,
            Key::PageUp => Scroll::PageUp,
            Key::PageDown => Scroll::PageDown,
            _ => return,
        };
        view.scroll_sidebar(by);
    }
}
/// A table to draw, from headers and rows written out as strings.
pub(super) fn table(headers: &[&str], rows: &[&[&str]]) -> Data {
    Data {
        headers: headers.iter().map(|h| (*h).to_owned()).collect(),
        kind: DataKind::Table(Arc::new(display::Table::new(
            rows.iter()
                .map(|row| row.iter().map(|c| (*c).to_owned()).collect())
                .collect(),
            Vec::new(),
        ))),
    }
}
/// A table of `count` rows, numbered so that a test can tell which of them
/// the panel is showing.
pub(super) fn numbered(count: usize) -> Data {
    let rows: Vec<Vec<String>> = (0..count).map(|i| vec![format!("row{i}")]).collect();
    Data {
        headers: vec!["head".to_owned()],
        kind: DataKind::Table(Arc::new(display::Table::new(rows, Vec::new()))),
    }
}
/// Put a table in the main panel, and tell the view, as a command would.
pub(super) fn show_content(tui: &Tui, session: &Arc<Mutex<Session>>, content: Data) {
    let mut session = session.lock().unwrap();
    session.set_content(content);
    tui.invalidate(session.view_state());
}
/// Put a table written out as strings in the main panel.
pub(super) fn show_table(
    tui: &Tui,
    session: &Arc<Mutex<Session>>,
    headers: &[&str],
    rows: &[&[&str]],
) {
    show_content(tui, session, table(headers, rows));
}
/// The rows of the main panel, top to bottom, with the borders and the
/// padding taken off.
pub(super) fn main_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
    let screen = Screen::new(Rect::new(0, 0, width, height), false);
    let inner = panel_block().inner(screen.main_panel);
    drawn(tui, width, height)
        .lines()
        .skip(usize::from(inner.y))
        .take(usize::from(inner.height))
        .map(|line| {
            // Each row is drawn quoted; the border and the padding are one
            // column each side of the text.
            let row: Vec<char> = line.chars().collect();
            let start = usize::from(inner.x) + 1;
            row[start..start + usize::from(inner.width)]
                .iter()
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}
/// The rows of the side panel, top to bottom, with the borders and the
/// padding taken off.
pub(super) fn side_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
    let screen = Screen::new(Rect::new(0, 0, width, height), true);
    let inner = panel_block().inner(screen.side_panel.expect("a side panel was asked for"));
    drawn(tui, width, height)
        .lines()
        .skip(usize::from(inner.y))
        .take(usize::from(inner.height))
        .map(|line| {
            // Each row is drawn quoted; the border and the padding are one
            // column each side of the text.
            let row: Vec<char> = line.chars().collect();
            let start = usize::from(inner.x) + 1;
            row[start..start + usize::from(inner.width)]
                .iter()
                .collect::<String>()
                .trim_end()
                .to_owned()
        })
        .collect()
}
/// The rows of the command input, top to bottom, with the borders and the
/// padding taken off.
///
/// Not trimmed at the right, unlike the other panels': the history's
/// indicator is drawn against that edge, so where it sits is part of what
/// a test is looking at.
pub(super) fn input_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
    let screen = Screen::new(Rect::new(0, 0, width, height), false);
    let inner = panel_block().inner(screen.input);
    drawn(tui, width, height)
        .lines()
        .skip(usize::from(inner.y))
        .take(usize::from(inner.height))
        .map(|line| {
            // Each row is drawn quoted; the border and the padding are one
            // column each side of the text.
            let row: Vec<char> = line.chars().collect();
            let start = usize::from(inner.x) + 1;
            row[start..start + usize::from(inner.width)]
                .iter()
                .collect()
        })
        .collect()
}
/// Show a side bar on the session, and tell the view about it, as running a
/// command would.
/// Gives back the list the side bar keeps every press it is given in.
///
/// The focus is left where it is: [`FakeSidebar`] does not ask for it, as
/// a side bar of text to read does not. A test which is about the focus
/// moving drives a real command instead; see
/// [`a_side_bar_which_asks_for_the_focus_is_given_it_as_it_opens`].
pub(super) fn show_side_bar(
    tui: &Tui,
    session: &Arc<Mutex<Session>>,
    title: &'static str,
    text: &'static str,
) -> Arc<Mutex<Vec<Key>>> {
    let side_bar = FakeSidebar::new(title, text);
    let keys = Arc::clone(&side_bar.keys);
    let mut session = session.lock().unwrap();
    session.show_sidebar(Box::new(side_bar), tui);
    taken_as_new(tui, &mut session);

    keys
}
/// Hand the view a side bar just shown, as the event which ran the command
/// showing it would: without this the side bar would still be new to the
/// next event, which would scroll it back to where it starts.
pub(super) fn taken_as_new(tui: &Tui, session: &mut Session) {
    tui.invalidate(session.view_state());
    if session.take_sidebar_new() {
        tui.scroll_side.set(None);
    }
}
/// Draw a frame and then feed a key press, in the order the event loop
/// does them.
///
/// How far a page is comes from the height of the last frame drawn, so a
/// key which arrives before anything has been drawn has no panel to go on.
///
/// The focus goes to the main panel, since the scrolling keys reach it
/// only there; which panel they reach is what
/// [`the_main_panels_selection_moves_only_while_it_has_the_focus`] is about.
pub(super) fn press_after_drawing(tui: &mut Tui, code: KeyCode) {
    tui.focus = Focus::Main;
    drawn(tui, 40, 20);
    tui.handle_event(press(code));
}
/// Type each line and press enter, as a user filling the history does.
///
/// At the prompt, which a user gets back to before typing: a line can
/// move the focus away from it -- `view` to the main panel.
pub(super) fn run_lines(tui: &mut Tui, lines: &[&str]) {
    for line in lines {
        tui.focus = Focus::Input;
        type_str(tui, line);
        tui.handle_event(press(KeyCode::Enter));
    }
}
/// Feed key presses to a fresh [`Tui`], as the event loop would.
pub(super) fn typed(codes: &[KeyCode]) -> Tui {
    let mut tui = tui();
    for &code in codes {
        tui.handle_event(press(code));
    }
    tui
}
/// Feed the characters of `text` to a [`Tui`], one key press each.
pub(super) fn type_str(tui: &mut Tui, text: &str) {
    for c in text.chars() {
        tui.handle_event(press(KeyCode::Char(c)));
    }
}
/// Candidates, as [`Session::complete`] would give them back.
pub(super) fn candidates(names: &[&str]) -> Vec<String> {
    names.iter().map(|&s| s.to_owned()).collect()
}
/// The same, as the session would hand them over.
pub(super) fn suggestions(names: &[&str]) -> Completion {
    Completion::Suggestions(candidates(names))
}
/// Draw a [`Tui`] into a terminal of the given size, and give back what it
/// looks like.
pub(super) fn drawn(tui: &Tui, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| tui.draw(frame)).unwrap();
    terminal.backend().to_string()
}
/// Draw a [`Tui`], and give back the text drawn as selected: the cells
/// with the styling a placeholder is marked with, in the order they are
/// drawn.
pub(super) fn selected(tui: &Tui, width: u16, height: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| tui.draw(frame)).unwrap();
    terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .filter(|cell| cell.modifier.contains(Modifier::REVERSED))
        .map(ratatui::buffer::Cell::symbol)
        .collect()
}
/// Draw a [`Tui`], and give back where the cursor landed -- `None` when it
/// is hidden.
pub(super) fn cursor(tui: &Tui, width: u16, height: u16) -> Option<Position> {
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| tui.draw(frame)).unwrap();

    let backend = terminal.backend();
    backend.cursor_visible().then(|| backend.cursor_position())
}
/// Lines of tracing's JSON with an event in each of `paths` of span
/// names, root first, each span carrying the field `n`.
pub(super) fn span_lines(paths: &[&[&str]]) -> Vec<String> {
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let spans: Vec<String> = path
                .iter()
                .enumerate()
                .map(|(n, name)| format!(r#"{{"name":"{name}","n":{n}}}"#))
                .collect();
            format!(
                r#"{{"timestamp":"2026-08-24T07:04:38.{i:06}Z","level":"INFO","fields":{{"message":"m"}},"spans":[{}]}}"#,
                spans.join(",")
            )
        })
        .collect()
}
/// A [`Tui`] over a session started on a file it is watching, and that
/// session.
pub(super) fn watching(input: &str) -> (Tui, Arc<Mutex<Session>>) {
    let mut session = Session::new(
        InputSource::Files(vec![PathBuf::from(input)]),
        Model::new(),
        None,
    );
    session.set_watching(true);
    let session = Arc::new(Mutex::new(session));
    (Tui::new(Arc::clone(&session)), session)
}
/// A [`Tui`] asking whether to run `command`, saved in the session, and that
/// session.
pub(super) fn confirming(command: &str) -> (Tui, Arc<Mutex<Session>>) {
    let input = InputSource::CommandLine(command.to_owned(), None);
    let mut session = Session::new(input, Model::new(), None);
    session.view_state.confirm_run = true;
    let session = Arc::new(Mutex::new(session));
    (Tui::new(Arc::clone(&session)), session)
}
