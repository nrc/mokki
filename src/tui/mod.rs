//! The terminal user interface.
//!
//! The screen is divided into four areas, laid out by [`Screen`]:
//!
//! ```plain
//! ┌──────────────────────────────────────────┐
//! │ status bar                     3 lines   │
//! ├───────────────────────────────┬──────────┤
//! │ main panel                    │ side     │
//! │                               │ panel    │
//! │                               │ (33%,    │
//! │                               │ optional)│
//! ├───────────────────────────────┴──────────┤
//! │ command input                  5 lines   │
//! └──────────────────────────────────────────┘
//! ```
//!
//! The line counts are of the text inside each panel; the border drawn around
//! it takes two more rows on the screen.
//!
//! The command input is the only area which takes keyboard input; everything
//! else is driven from there.

use std::cell::RefCell;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::layout::Rect;
use ratatui::widgets::Paragraph;
use ratatui::{DefaultTerminal, Frame};

use crate::session::{Session, View, ViewState};

mod screen;
mod wrap;

use screen::{Screen, panel_block};
use wrap::wrap;

/// The prompt drawn at the start of the command input.
const PROMPT: &str = "> ";

/// Report a terminal failure in the same shape as the errors found on startup.
fn terminal_error(e: io::Error) -> Vec<String> {
    vec![format!("terminal: {e}")]
}

/// The state of the TUI: the crate's one [`View`].
pub struct Tui {
    /// The session being displayed, which every command typed here runs against.
    session: Arc<Mutex<Session>>,
    /// The text typed into the command input, without the [`PROMPT`].
    input: String,
    /// Where in `input` the next character goes, as a byte index.
    ///
    /// A byte index rather than a character count so that inserting and
    /// deleting are `String` operations; it is always on a character boundary,
    /// which is what every move through it is careful to keep.
    cursor: usize,
    /// The line last handed to the session, drawn above the prompt so that
    /// what the screen shows has the line which asked for it in view. Empty
    /// until something has been run.
    previous: String,
    /// The completion being cycled through, while one is; see [`Cycle`].
    cycle: Option<Cycle>,
    /// What the session last said to draw; see [`Shown`].
    shown: RefCell<Shown>,
}

/// The parts of a [`ViewState`] the TUI draws, as of the last
/// [`View::invalidate`].
///
/// Copied out of the session rather than read from it while drawing, and held
/// in a `RefCell` because `invalidate` takes `&self`: the session calls it from
/// inside `Session::handle_input`, so it is already locked and the view cannot
/// take it again to reach a `&mut self`.
#[derive(Debug, Clone, PartialEq, Default)]
struct Shown {
    /// The main panel's text.
    content: String,
    /// The status bar's border label.
    status_title: String,
    /// The status bar's text. Always there, unlike the side bar's: the bar is
    /// drawn whether or not it has anything to say.
    status: String,
    /// The side bar's title and its text, or `None` when there is no side bar.
    /// The side panel is shown exactly when the session has one.
    side_bar: Option<(String, String)>,
    /// What the session has to say about the line last run, drawn in the input
    /// panel under it. Empty when there is nothing to say.
    input_message: String,
}

impl Shown {
    fn new(state: &ViewState) -> Shown {
        Shown {
            content: state.content.clone(),
            status_title: state.status.title(),
            status: state.status.display(),
            side_bar: state
                .side_bar
                .as_deref()
                .map(|side_bar| (side_bar.title(), side_bar.display())),
            input_message: state.input_message.clone(),
        }
    }
}

/// The candidates from [`Session::complete`], and which of them is on show.
///
/// Cycling replaces the whole prompt with a candidate as the user moves
/// through the list, so the text the prompt held first has to be kept
/// somewhere to put back if they give up on it.
#[derive(Debug, Clone, PartialEq)]
struct Cycle {
    /// What the prompt held when the cycle started; `esc` puts it back.
    original: String,
    /// Every candidate, in the order the session gave them. Never fewer than
    /// two -- one candidate is taken rather than cycled through.
    candidates: Vec<String>,
    /// Which candidate is in the prompt.
    index: usize,
}

impl Tui {
    pub fn new(session: Arc<Mutex<Session>>) -> Tui {
        // Taken now rather than left empty until the first command: the first
        // frame is drawn before any event arrives, and the session already has
        // the model it was built around.
        let shown = Shown::new(session.lock().expect("session lock poisoned").view_state());

        Tui {
            session,
            input: String::new(),
            cursor: 0,
            previous: String::new(),
            cycle: None,
            shown: RefCell::new(shown),
        }
    }

    /// The session, locked.
    fn session(&self) -> MutexGuard<'_, Session> {
        // A poisoned lock means something already panicked while holding the
        // session; there is nothing useful left to display either way.
        self.session.lock().expect("session lock poisoned")
    }

    /// Whether the session has ended, which is the only way the loop stops.
    fn terminated(&self) -> bool {
        self.session().terminated()
    }

    /// Draw, wait for an event, repeat, until the user quits.
    fn event_loop(&mut self, mut terminal: DefaultTerminal) -> io::Result<()> {
        while !self.terminated() {
            terminal.draw(|frame| self.draw(frame))?;
            self.handle_event(event::read()?);
        }

        Ok(())
    }

    /// The byte index of the character before the cursor, or `None` at the
    /// start of the input.
    fn prev_boundary(&self) -> Option<usize> {
        self.input[..self.cursor]
            .chars()
            .next_back()
            .map(|c| self.cursor - c.len_utf8())
    }

    /// The byte index just past the character under the cursor, or `None` at
    /// the end of the input.
    fn next_boundary(&self) -> Option<usize> {
        self.input[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    /// Type one character at the cursor.
    fn insert(&mut self, c: char) {
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Insert pasted text at the cursor.
    ///
    /// The prompt is one line, so the newlines a pasted log line or a wrapped
    /// command brings with it would corrupt the drawing: those become spaces,
    /// and the other control characters are dropped, leaving one line of text.
    fn paste(&mut self, text: &str) {
        let flattened: String = text
            .chars()
            .filter_map(|c| match c {
                '\n' | '\r' | '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect();

        self.input.insert_str(self.cursor, &flattened);
        self.cursor += flattened.len();
    }

    /// Delete the character before the cursor, if there is one.
    fn backspace(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.input.remove(prev);
            self.cursor = prev;
        }
    }

    /// Delete the character under the cursor, if there is one.
    fn delete(&mut self) {
        if self.next_boundary().is_some() {
            self.input.remove(self.cursor);
        }
    }

    /// Move the cursor one character towards the start.
    fn move_left(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.cursor = prev;
        }
    }

    /// Move the cursor one character towards the end.
    fn move_right(&mut self) {
        if let Some(next) = self.next_boundary() {
            self.cursor = next;
        }
    }

    /// Replace the whole prompt, leaving the cursor at the end of it.
    fn set_input(&mut self, text: String) {
        self.input = text;
        self.cursor = self.input.len();
    }

    /// Hand the typed line to the session, and start a fresh one.
    ///
    /// The prompt is cleared first: the session may draw through the view
    /// while handling the line, and what it draws is the next prompt, not the
    /// line being run.
    fn submit(&mut self) {
        let line = std::mem::take(&mut self.input);
        self.cursor = 0;
        // A blank line runs nothing, so it does not take the place above the
        // prompt either -- pressing enter to look at the screen must not wipe
        // the line which put it there.
        if !line.trim().is_empty() {
            self.previous = line.clone();
        }
        // `invalidate` deliberately takes no lock, so handing the session to
        // itself here cannot deadlock against the guard this holds.
        self.session().handle_input(&line, self);
    }

    /// Complete the prompt, asking the session what it could become.
    fn complete(&mut self) {
        let candidates = self.session().complete(&self.input);
        self.complete_with(candidates);
    }

    /// Act on a list of completions: take the only one, cycle through several,
    /// and leave the prompt alone when there are none.
    ///
    /// Split from [`Tui::complete`] so the tests can supply candidates without
    /// a session which can produce them.
    fn complete_with(&mut self, candidates: Vec<String>) {
        match candidates.len() {
            0 => {}
            1 => {
                let only = candidates.into_iter().next().expect("one candidate");
                self.set_input(only);
            }
            _ => {
                self.cycle = Some(Cycle {
                    original: self.input.clone(),
                    candidates,
                    index: 0,
                });
                self.show_candidate();
            }
        }
    }

    /// Put the candidate the cycle has reached into the prompt.
    fn show_candidate(&mut self) {
        if let Some(cycle) = &self.cycle {
            let shown = cycle.candidates[cycle.index].clone();
            self.set_input(shown);
        }
    }

    /// Move to the next candidate, or the previous one, wrapping at each end.
    fn step_cycle(&mut self, forwards: bool) {
        if let Some(cycle) = &mut self.cycle {
            let len = cycle.candidates.len();
            // Stepping back is `+ len - 1` rather than `- 1`, which would
            // underflow at the first candidate instead of wrapping to the last.
            cycle.index = if forwards {
                (cycle.index + 1) % len
            } else {
                (cycle.index + len - 1) % len
            };
        }

        self.show_candidate();
    }

    /// Leave the cycle, keeping the candidate on show.
    fn accept_cycle(&mut self) {
        self.cycle = None;
    }

    /// Leave the cycle, putting back what the prompt held before it started.
    fn cancel_cycle(&mut self) {
        if let Some(cycle) = self.cycle.take() {
            self.set_input(cycle.original);
        }
    }

    fn draw(&self, frame: &mut Frame) {
        let shown = self.shown.borrow();
        let screen = Screen::new(frame.area(), shown.side_bar.is_some());

        // Unwrapped, unlike the side bar: `Status::display` gives exactly the
        // three lines the bar is tall, so wrapping a long one would push the
        // lines below it off the bar altogether. A line too wide for the
        // screen is truncated instead.
        frame.render_widget(
            Paragraph::new(shown.status.as_str())
                .block(panel_block().title(shown.status_title.as_str())),
            screen.status_bar,
        );
        // No title on the main panel: it is what the screen is for, and a label
        // would only spend part of the border saying so.
        frame.render_widget(
            Paragraph::new(shown.content.as_str()).block(panel_block()),
            screen.main_panel,
        );
        // The side panel is labelled, since what is in it changes: the label is
        // the controller's own title, so a side bar names itself.
        if let Some((area, (title, text))) = screen.side_panel.zip(shown.side_bar.as_ref()) {
            // Wrapped here rather than by the controller, which never learns
            // how wide the panel it fills is, and rather than by `Paragraph`,
            // whose own wrapping has no hanging indent to offer. The block
            // has already taken its border and padding out of `inner`, so
            // that width is the columns the text really gets.
            let block = panel_block().title(title.as_str());
            let text = wrap(text, block.inner(area).width);
            frame.render_widget(Paragraph::new(text).block(block), area);
        }

        self.draw_input(frame, screen.input);
    }

    fn draw_input(&self, frame: &mut Frame, area: Rect) {
        // Untitled, like the main panel: the prompt inside it already says what
        // it is.
        let block = panel_block();
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.is_empty() {
            return;
        }

        let lines = self.input_lines(inner.width);
        // The prompt is the last line, and the one the user is looking at, so
        // it is the top of the panel which is given up when there are more
        // lines than rows.
        let hidden = lines.len().saturating_sub(usize::from(inner.height));
        let prompt_row = u16::try_from(lines.len() - hidden - 1).unwrap_or(u16::MAX);
        frame.render_widget(Paragraph::new(lines[hidden..].join("\n")), inner);

        let y = inner.y.saturating_add(prompt_row).min(inner.bottom() - 1);

        if let Some(cycle) = &self.cycle {
            // Which candidate of how many, against the right edge of the
            // prompt's own row and drawn last, so that a long candidate runs
            // under it rather than over it.
            let indicator = format!("{}/{}", cycle.index + 1, cycle.candidates.len());
            let width = u16::try_from(indicator.chars().count())
                .unwrap_or(u16::MAX)
                .min(inner.width);
            let area = Rect::new(inner.right() - width, y, width, 1);
            frame.render_widget(Paragraph::new(indicator).right_aligned(), area);

            // No cursor while cycling: the prompt holds a candidate rather
            // than anything the user typed, so there is nowhere in it to point
            // at, and leaving the cursor behind would suggest otherwise.
            return;
        }

        // Counting characters is only right while the input is narrow enough
        // to fit and plain enough for one column per character; scrolling and
        // wide characters are for when the input actually does something.
        let before = u16::try_from(self.input[..self.cursor].chars().count()).unwrap_or(u16::MAX);
        let offset = u16::try_from(PROMPT.len())
            .unwrap_or(u16::MAX)
            .saturating_add(before);
        let x = inner.x.saturating_add(offset).min(inner.right() - 1);
        frame.set_cursor_position((x, y));
    }

    /// The input panel's lines, top to bottom: the line last run, what the
    /// session said about it, and the line being typed.
    ///
    /// Only the lines which have something in them, so the prompt starts at
    /// the top of an empty panel and moves down as the lines above it appear;
    /// the last line is always the prompt.
    fn input_lines(&self, width: u16) -> Vec<String> {
        let mut lines = Vec::new();

        if !self.previous.is_empty() {
            lines.push(format!("{PROMPT}{}", self.previous));
        }

        let message = &self.shown.borrow().input_message;
        if !message.is_empty() {
            // Indented to the width of the prompt rather than given one: the
            // message is the session talking, not a line the user typed. It is
            // wrapped in the width left over, so the indent cannot push it past
            // the panel's edge; `wrap` indents its own continuation lines
            // again, which sets them apart from the start of the message.
            let indent = " ".repeat(PROMPT.len());
            let room = width.saturating_sub(u16::try_from(PROMPT.len()).unwrap_or(u16::MAX));
            lines.extend(wrap(message, room).lines().map(|l| format!("{indent}{l}")));
        }

        lines.push(format!("{PROMPT}{}", self.input));

        lines
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            // Terminals which report key repeats and releases would otherwise
            // type each key more than once.
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            // A paste is not a key press, but it is still the user putting
            // text in the prompt, so it ends any cycle the way typing does.
            Event::Paste(text) => {
                self.accept_cycle();
                self.paste(&text);
            }
            _ => {}
        }

        // Commands hand the view its new state through `invalidate`, but the
        // keys handled here change the session without running one -- ctrl-c
        // ends it, esc closes the side bar -- so the state is taken again
        // after every event, through the same one place which reads it.
        let session = self.session();
        self.invalidate(session.view_state());
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            // Ending goes through the session rather than straight to a flag
            // here, so that ctrl-c ends the program the same way the `exit`
            // command does, and anything else watching the session -- a
            // session file, another view -- sees the same ending.
            self.session().exit();
            return;
        }

        // Everything else goes to the command input, the only part of the TUI
        // which takes input. Modified keys are left alone, to keep them free
        // for commands bound later -- including during a cycle, so that a
        // chord aimed at a command yet to exist does not end one.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }

        // While cycling, up and down walk the candidates and esc gives up on
        // them; every other key takes the candidate on show and then does what
        // it always does, so cycling never swallows a keystroke.
        if self.cycle.is_some() {
            match key.code {
                KeyCode::Up => {
                    self.step_cycle(false);
                    return;
                }
                KeyCode::Down => {
                    self.step_cycle(true);
                    return;
                }
                KeyCode::Esc => {
                    self.cancel_cycle();
                    return;
                }
                _ => self.accept_cycle(),
            }
        }

        match key.code {
            KeyCode::Char(c) => self.insert(c),
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Enter => self.submit(),
            KeyCode::Tab => self.complete(),
            // Esc reaches the session only once nothing here has a use for it:
            // a cycle takes it first, above, and closing is what is left.
            KeyCode::Esc => self.session().close(),
            _ => {}
        }
    }
}

impl View for Tui {
    /// Take a copy of everything the TUI draws from.
    ///
    /// Deliberately does not touch the session: this is called from inside
    /// `Session::handle_input`, which holds the session's lock, so asking for
    /// it here would deadlock.
    fn invalidate(&self, state: &ViewState) {
        *self.shown.borrow_mut() = Shown::new(state);
    }

    /// Run the TUI until the user quits.
    ///
    /// Takes over the terminal, so it must only be called once the program is
    /// sure it is going to run: anything which can fail on startup should have
    /// failed before we get here.
    fn run(&mut self) -> Result<(), Vec<String>> {
        // Puts the terminal into raw mode and the alternate screen, and installs
        // a panic hook which restores both, so a panic below does not leave the
        // user's terminal unusable.
        let terminal = match ratatui::try_init() {
            Ok(terminal) => terminal,
            Err(e) => {
                // Starting up is not all-or-nothing: raw mode can be on even
                // though entering the alternate screen failed. Any error from
                // undoing what was never done is not worth reporting over the
                // error which actually stopped us.
                let _ = ratatui::try_restore();
                return Err(terminal_error(e));
            }
        };

        // Bracketed paste is not part of ratatui's setup. Without it a paste
        // arrives one key event at a time, which is both slow and
        // indistinguishable from typing; a terminal which does not support it
        // simply never sends `Event::Paste`, and pasting still types.
        if let Err(e) = execute!(io::stdout(), EnableBracketedPaste) {
            ratatui::restore();
            return Err(terminal_error(e));
        }

        let result = self.event_loop(terminal);
        // Undone before `restore`, and separately from it: ratatui's panic
        // hook does not know about bracketed paste, so leaving it on would
        // outlive us and confuse whatever reads the terminal next.
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();

        result.map_err(terminal_error)
    }
}

#[cfg(test)]
mod tests {

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    use super::*;
    use crate::input::NoInput;
    use crate::model::Model;
    use crate::session::SidebarController;

    /// A key press with no modifiers.
    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// The quit key.
    fn ctrl_c() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    /// A session which has read nothing, as one started with no input files
    /// and no command line.
    fn session() -> Arc<Mutex<Session>> {
        Arc::new(Mutex::new(Session::new(&NoInput, Model::new())))
    }

    /// A [`Tui`] over an empty session, and that session, so a test can look at
    /// both sides of the seam.
    fn bound() -> (Tui, Arc<Mutex<Session>>) {
        let session = session();
        (Tui::new(Arc::clone(&session)), session)
    }

    /// A [`Tui`] over an empty session, for the tests which never look at it.
    fn tui() -> Tui {
        bound().0
    }

    /// A side bar with a fixed title and contents, so that a test can see one
    /// drawn.
    struct FakeSidebar {
        title: &'static str,
        text: &'static str,
    }

    impl SidebarController for FakeSidebar {
        fn title(&self) -> String {
            self.title.to_owned()
        }

        fn display(&self) -> String {
            self.text.to_owned()
        }

        fn on_press(&mut self, _c: char, _session: &mut Session, _view: &dyn View) {}
    }

    /// Show a side bar on the session, and tell the view about it, as running a
    /// command would.
    fn show_side_bar(
        tui: &Tui,
        session: &Arc<Mutex<Session>>,
        title: &'static str,
        text: &'static str,
    ) {
        let mut session = session.lock().unwrap();
        session.show_sidebar(Box::new(FakeSidebar { title, text }));
        tui.invalidate(session.view_state());
    }

    /// Feed key presses to a fresh [`Tui`], as the event loop would.
    fn typed(codes: &[KeyCode]) -> Tui {
        let mut tui = tui();
        for &code in codes {
            tui.handle_event(press(code));
        }
        tui
    }

    /// Feed the characters of `text` to a [`Tui`], one key press each.
    fn type_str(tui: &mut Tui, text: &str) {
        for c in text.chars() {
            tui.handle_event(press(KeyCode::Char(c)));
        }
    }

    /// Candidates, as [`Session::complete`] would give them back.
    fn candidates(names: &[&str]) -> Vec<String> {
        names.iter().map(|&s| s.to_owned()).collect()
    }

    /// Draw a [`Tui`] into a terminal of the given size, and give back what it
    /// looks like.
    fn drawn(tui: &Tui, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| tui.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    /// Draw a [`Tui`], and give back where the cursor landed -- `None` when it
    /// is hidden.
    fn cursor(tui: &Tui, width: u16, height: u16) -> Option<Position> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| tui.draw(frame)).unwrap();

        let backend = terminal.backend();
        backend.cursor_visible().then(|| backend.cursor_position())
    }

    #[test]
    fn typing_goes_to_the_command_input() {
        let tui = typed(&[KeyCode::Char('h'), KeyCode::Char('i')]);
        assert_eq!(tui.input, "hi");
    }

    #[test]
    fn backspace_deletes_the_last_character() {
        let tui = typed(&[KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Backspace]);
        assert_eq!(tui.input, "h");
        assert_eq!(tui.cursor, 1);

        // Backspacing an empty input is not an error.
        let tui = typed(&[KeyCode::Backspace]);
        assert_eq!(tui.input, "");
        assert_eq!(tui.cursor, 0);
    }

    #[test]
    fn keys_with_nothing_bound_to_them_are_ignored() {
        // `up` is bound only while cycling, and `home` not at all.
        let tui = typed(&[
            KeyCode::Char('a'),
            KeyCode::Up,
            KeyCode::F(2),
            KeyCode::Home,
        ]);
        assert_eq!(tui.input, "a");
        assert!(!tui.terminated());
        assert!(tui.shown.borrow().side_bar.is_none());
    }

    #[test]
    fn typing_inserts_at_the_cursor() {
        let mut tui = tui();
        type_str(&mut tui, "helo");
        tui.handle_event(press(KeyCode::Left));
        type_str(&mut tui, "l");

        assert_eq!(tui.input, "hello");
        // The typed character pushes the cursor along with it, so the rest of
        // a word can be typed in without moving right again.
        assert_eq!(tui.cursor, 4);
    }

    #[test]
    fn the_cursor_stops_at_both_ends() {
        let mut tui = tui();
        type_str(&mut tui, "hi");

        for _ in 0..5 {
            tui.handle_event(press(KeyCode::Left));
        }
        assert_eq!(tui.cursor, 0);

        for _ in 0..5 {
            tui.handle_event(press(KeyCode::Right));
        }
        assert_eq!(tui.cursor, 2);
    }

    #[test]
    fn backspace_and_delete_take_the_characters_either_side_of_the_cursor() {
        let mut tui = tui();
        type_str(&mut tui, "abc");
        tui.handle_event(press(KeyCode::Left));

        // Cursor between `b` and `c`: backspace takes the `b`, delete the `c`.
        tui.handle_event(press(KeyCode::Backspace));
        assert_eq!((tui.input.as_str(), tui.cursor), ("ac", 1));

        tui.handle_event(press(KeyCode::Delete));
        assert_eq!((tui.input.as_str(), tui.cursor), ("a", 1));

        // Delete at the end of the input has nothing to take.
        tui.handle_event(press(KeyCode::Delete));
        assert_eq!((tui.input.as_str(), tui.cursor), ("a", 1));
    }

    #[test]
    fn editing_moves_a_whole_character_at_a_time() {
        // The cursor is a byte index, so a character which is more than one
        // byte would leave it mid-character if it moved by bytes.
        let mut tui = tui();
        type_str(&mut tui, "é中");
        assert_eq!(tui.cursor, 5);

        tui.handle_event(press(KeyCode::Left));
        assert_eq!(tui.cursor, 2);
        tui.handle_event(press(KeyCode::Backspace));
        assert_eq!((tui.input.as_str(), tui.cursor), ("中", 0));

        tui.handle_event(press(KeyCode::Delete));
        assert_eq!((tui.input.as_str(), tui.cursor), ("", 0));
    }

    #[test]
    fn pasted_text_lands_at_the_cursor() {
        let mut tui = tui();
        type_str(&mut tui, "ac");
        tui.handle_event(press(KeyCode::Left));
        tui.handle_event(Event::Paste("b".to_owned()));

        assert_eq!((tui.input.as_str(), tui.cursor), ("abc", 2));
    }

    #[test]
    fn a_paste_is_flattened_onto_the_one_line_of_the_prompt() {
        // Copying a log line brings its newline along, and the prompt has only
        // the one line to put it on.
        let mut tui = tui();
        tui.handle_event(Event::Paste("one\ntwo\u{7}\n".to_owned()));

        assert_eq!(tui.input, "one two ");
        assert_eq!(tui.cursor, tui.input.len());
    }

    #[test]
    fn enter_submits_the_line_to_the_session() {
        let (mut tui, session) = bound();
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Enter));

        // Cleared before the session sees the line, so a redraw from inside
        // `handle_input` shows the next prompt rather than the line running.
        assert_eq!(tui.input, "");
        assert_eq!(tui.cursor, 0);
        // The line ran, and what it did came back through `invalidate`
        // rather than being read from the session afterwards.
        assert!(session.lock().unwrap().has_sidebar());
        assert!(tui.shown.borrow().side_bar.is_some());
    }

    #[test]
    fn enter_and_tab_on_an_empty_prompt_do_nothing() {
        // Both hand the line to the session, which finds no command in it.
        // Neither may take that as an error: this is what the keys do most of
        // the time a user leans on them.
        let (mut tui, session) = bound();
        tui.handle_event(press(KeyCode::Enter));
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!((tui.input.as_str(), tui.cursor), ("", 0));
        assert!(tui.cycle.is_none());
        assert!(!session.lock().unwrap().terminated());
    }

    #[test]
    fn a_command_nobody_knows_is_shown_rather_than_run() {
        // The session puts the problem in the status bar, and the view has to
        // be told, or the bar would still be showing the message before it.
        let mut tui = tui();
        type_str(&mut tui, "zzz");
        tui.handle_event(press(KeyCode::Enter));

        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("no command matches `zzz`"), "{drawn}");
    }

    #[test]
    fn tab_asks_the_session_for_completions() {
        // `Session::complete` is still a stub which finds nothing, so what tab
        // does end to end is all this can show: the prompt is left as it was.
        let mut tui = tui();
        type_str(&mut tui, "he");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!((tui.input.as_str(), tui.cursor), ("he", 2));
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn no_completions_leave_the_prompt_alone() {
        let mut tui = tui();
        type_str(&mut tui, "xyz");
        tui.complete_with(candidates(&[]));

        assert_eq!((tui.input.as_str(), tui.cursor), ("xyz", 3));
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn a_single_completion_replaces_the_prompt() {
        let mut tui = tui();
        type_str(&mut tui, "he");
        tui.complete_with(candidates(&["help"]));

        assert_eq!(tui.input, "help");
        // Ready to keep typing where the completion left off.
        assert_eq!(tui.cursor, 4);
        // Nothing to cycle through, so nothing to leave.
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn several_completions_are_cycled_through() {
        let mut tui = tui();
        type_str(&mut tui, "e");
        tui.complete_with(candidates(&["exit", "export", "echo"]));
        assert_eq!(tui.input, "exit");

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "export");
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "echo");

        // Both directions wrap, so a list can be walked either way round.
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "exit");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.input, "echo");
    }

    #[test]
    fn esc_puts_back_what_was_typed_before_the_cycle() {
        let mut tui = tui();
        type_str(&mut tui, "e");
        tui.complete_with(candidates(&["exit", "export"]));
        tui.handle_event(press(KeyCode::Down));

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!((tui.input.as_str(), tui.cursor), ("e", 1));
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn any_other_key_takes_the_candidate_and_is_still_handled() {
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export"]));

        // The keystroke which ends the cycle is not swallowed by ending it.
        tui.handle_event(press(KeyCode::Char('!')));
        assert_eq!(tui.input, "exit!");
        assert!(tui.cycle.is_none());

        // And the candidate stays put once the cycle is over: esc no longer
        // has anything to go back to.
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.input, "exit!");
    }

    #[test]
    fn esc_closes_the_side_bar() {
        let (mut tui, session) = bound();
        session.lock().unwrap().show_sidebar(Box::new(FakeSidebar {
            title: "help",
            text: "the help text",
        }));
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Esc));

        assert!(!session.lock().unwrap().has_sidebar());
        // Closing is all esc does: the line being typed is not the side bar,
        // and is still there to finish.
        assert_eq!((tui.input.as_str(), tui.cursor), ("help", 4));
    }

    #[test]
    fn esc_does_not_close_the_side_bar_while_cycling() {
        // Cycling has its own use for esc -- putting back the text a candidate
        // replaced -- and that use comes first, so the side bar stays open.
        let (mut tui, session) = bound();
        session.lock().unwrap().show_sidebar(Box::new(FakeSidebar {
            title: "help",
            text: "the help text",
        }));
        type_str(&mut tui, "e");
        tui.complete_with(candidates(&["exit", "export"]));

        tui.handle_event(press(KeyCode::Esc));

        assert_eq!(tui.input, "e");
        assert!(session.lock().unwrap().has_sidebar());

        // The cycle is over, so the next esc closes as usual.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }

    #[test]
    fn a_paste_ends_a_cycle_as_typing_does() {
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export"]));
        tui.handle_event(Event::Paste(" now".to_owned()));

        assert_eq!(tui.input, "exit now");
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn a_modified_key_does_not_end_a_cycle() {
        // Chords are being kept for commands bound later; ending the cycle on
        // one would make those commands change the prompt as a side effect.
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export"]));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::ALT,
        )));

        assert_eq!(tui.input, "exit");
        assert!(tui.cycle.is_some());
    }

    #[test]
    fn ctrl_c_quits() {
        let mut tui = tui();
        tui.handle_event(ctrl_c());

        assert!(tui.terminated());
        // The `c` is not also typed into the command input.
        assert_eq!(tui.input, "");
    }

    #[test]
    fn the_exit_command_ends_the_loop() {
        // The command sets the flag on the view state it hands back, which is
        // what the session reports as having terminated.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "exit");
        assert!(!tui.terminated());

        tui.handle_event(press(KeyCode::Enter));
        assert!(tui.terminated());
    }

    #[test]
    fn a_terminated_session_ends_the_loop() {
        // A session which ended without a command to invalidate the view --
        // reloaded that way, or ended by something else holding it -- stops
        // the loop all the same, with no event needed to notice.
        let (tui, session) = bound();
        assert!(!tui.terminated());

        session.lock().unwrap().exit();
        assert!(tui.terminated());
    }

    #[test]
    fn an_event_which_does_nothing_does_not_quit() {
        // The terminate check runs after every event, including the ones no key
        // is bound to, so it has to read the session rather than assume.
        let (mut tui, _session) = bound();
        tui.handle_event(press(KeyCode::F(2)));
        tui.handle_event(Event::Resize(10, 10));

        assert!(!tui.terminated());
    }

    #[test]
    fn ctrl_c_tells_the_session_to_exit() {
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_c());

        assert!(tui.terminated());
        assert!(session.lock().unwrap().terminated());
    }

    #[test]
    fn other_modified_keys_are_left_free_for_later() {
        let mut tui = tui();
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('a'), modifiers)));
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, modifiers)));
        }

        assert_eq!(tui.input, "");
        assert!(!tui.terminated());
    }

    #[test]
    fn shifted_characters_are_typed() {
        let mut tui = tui();
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.input, "A");
    }

    #[test]
    fn only_key_presses_are_acted_on() {
        let mut tui = tui();
        let mut key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            key.kind = kind;
            tui.handle_event(Event::Key(key));
        }
        tui.handle_event(Event::Resize(10, 10));
        tui.handle_event(Event::FocusLost);

        assert_eq!(tui.input, "");
    }

    #[test]
    fn the_side_panel_follows_the_session_s_side_bar() {
        // The panel is not the view's to show or hide: it is there for as long
        // as the session has a side bar to put in it.
        let (tui, session) = bound();
        assert!(tui.shown.borrow().side_bar.is_none());

        show_side_bar(&tui, &session, "help", "the help text");
        assert_eq!(
            tui.shown.borrow().side_bar,
            Some(("help".to_owned(), "the help text".to_owned()))
        );

        session.lock().unwrap().close();
        tui.invalidate(session.lock().unwrap().view_state());
        assert!(tui.shown.borrow().side_bar.is_none());
    }

    #[test]
    fn the_status_bar_shows_what_the_session_s_status_says() {
        // Both lines of it which have anything in them for a fresh session:
        // the input it was started on, and the opening message.
        let tui = tui();
        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("<- No input"), "{drawn}");
        assert!(drawn.contains("Type `help` for help"), "{drawn}");
    }

    #[test]
    fn invalidate_takes_the_status_as_well_as_the_content() {
        // The status changes without the user typing anything into it -- here
        // by a side bar being shown and hidden again -- so the bar has to be
        // redrawn from each `invalidate`, not just taken once at startup.
        let (tui, session) = bound();

        show_side_bar(&tui, &session, "help", "the help text");
        assert!(drawn(&tui, 80, 16).contains("<esc> to hide side bar"));

        session.lock().unwrap().close();
        tui.invalidate(session.lock().unwrap().view_state());
        assert!(!drawn(&tui, 80, 16).contains("<esc> to hide side bar"));
    }

    #[test]
    fn invalidate_takes_the_content_for_the_main_panel() {
        let (tui, session) = bound();
        session.lock().unwrap().set_content("one\ntwo");
        tui.invalidate(session.lock().unwrap().view_state());

        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("one"), "{drawn}");
        assert!(drawn.contains("two"), "{drawn}");
    }

    #[test]
    fn a_new_tui_shows_the_session_as_it_stands() {
        // The first frame is drawn before any event, so waiting for an
        // `invalidate` to fill the panels would show an empty screen until the
        // user typed something.
        let session = session();
        session.lock().unwrap().set_content("already here");
        let tui = Tui::new(Arc::clone(&session));

        assert!(drawn(&tui, 40, 16).contains("already here"));
    }

    #[test]
    fn drawing_shows_every_panel() {
        let (tui, session) = bound();
        let full_width = drawn(&tui, 40, 16);
        // The status bar wears the session's own title.
        assert!(full_width.contains("Sawmill"), "{full_width}");
        // Only the status bar and the side bar are labelled, so the borders
        // around the main panel and the command input carry no text at all.
        // Looked for along the borders alone rather than anywhere on the
        // screen: the status bar's opening message talks about commands.
        let borders = full_width
            .lines()
            .filter(|line| line.contains('┌') || line.contains('└'))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!borders.contains("main"), "{borders}");
        assert!(!borders.contains("command"), "{borders}");

        // Both short enough for a side panel a quarter of 40 columns wide,
        // which is all this is looking at.
        show_side_bar(&tui, &session, "help", "text");
        let with_side = drawn(&tui, 40, 16);
        // The side panel wears the controller's own title, and shows what the
        // controller displays.
        assert!(with_side.contains("help"), "{with_side}");
        assert!(with_side.contains("text"), "{with_side}");
    }

    #[test]
    fn the_side_panel_is_drawn_wrapped() {
        // The width comes from the panel, so this is what says the wrapping
        // is reached from `draw` at all, and against the right width.
        let (tui, session) = bound();
        show_side_bar(&tui, &session, "help", "a line of words too long for it");

        let drawn = drawn(&tui, 40, 16);
        // A third of 40 columns is 13, less the border and the padding: 9.
        assert!(drawn.contains("│ a line of │"), "{drawn}");
        assert!(drawn.contains("│   words   │"), "{drawn}");
    }

    #[test]
    fn every_panel_keeps_a_space_between_its_border_and_its_text() {
        let (tui, session) = bound();
        session.lock().unwrap().set_content("content");
        show_side_bar(&tui, &session, "help", "text");
        let mut tui = tui;
        tui.set_input("hello".to_owned());

        // The padding is inside the block, so it shows up as a column of
        // spaces down each edge rather than as a wider panel.
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("│ content"), "{drawn}");
        assert!(drawn.contains("│ text"), "{drawn}");
        assert!(drawn.contains("│ > hello"), "{drawn}");
        for line in drawn.lines().filter(|l| l.starts_with('│')) {
            assert!(line.ends_with(" │"), "{line:?}");
        }
    }

    #[test]
    fn the_command_input_is_drawn_after_the_prompt() {
        let mut tui = tui();
        tui.set_input("hello".to_owned());

        assert!(drawn(&tui, 40, 16).contains("> hello"));
    }

    #[test]
    fn the_cursor_follows_the_text_it_is_in() {
        let mut tui = tui();
        tui.set_input("hello".to_owned());
        let end = cursor(&tui, 40, 16).expect("the cursor is shown while typing");

        tui.handle_event(press(KeyCode::Left));
        let moved = cursor(&tui, 40, 16).expect("the cursor is shown while typing");
        assert_eq!(moved.x + 1, end.x);
        assert_eq!(moved.y, end.y);
    }

    /// Put a message in the input panel, and tell the view, as a command
    /// which had something to say would.
    fn show_input_message(tui: &Tui, session: &Arc<Mutex<Session>>, message: &str) {
        let mut session = session.lock().unwrap();
        session.set_input_message(message);
        tui.invalidate(session.view_state());
    }

    #[test]
    fn the_line_last_run_is_drawn_above_the_prompt() {
        let (mut tui, _session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        type_str(&mut tui, "ex");

        let drawn = drawn(&tui, 40, 16);
        // Both wear the prompt, and the rows are drawn in order, so the line
        // which ran comes first in the string as well as on the screen.
        let above = drawn.find("> help").expect("the line which ran");
        let below = drawn.find("> ex").expect("the line being typed");
        assert!(above < below, "{drawn}");
    }

    #[test]
    fn a_blank_line_does_not_replace_the_line_above_the_prompt() {
        // Enter at an empty prompt runs nothing, so there is nothing new to
        // show above it -- and what is there has to stay.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        tui.handle_event(press(KeyCode::Enter));

        assert!(drawn(&tui, 40, 16).contains("> help"));
    }

    #[test]
    fn nothing_is_drawn_above_the_prompt_until_a_line_has_been_run() {
        // The panel's first row is the prompt itself, rather than an empty
        // row wearing one, which would read as a line which ran and did
        // nothing.
        let tui = tui();
        let drawn = drawn(&tui, 40, 16);
        assert_eq!(drawn.matches('>').count(), 1, "{drawn}");
    }

    #[test]
    fn the_message_sits_between_them_without_a_prompt() {
        let (mut tui, session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        show_input_message(&tui, &session, "showing help");

        // Two columns in, where the prompt would have put the text, but with
        // no prompt of its own: the message is the session talking.
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("│ > help"), "{drawn}");
        assert!(drawn.contains("│   showing help"), "{drawn}");
        assert!(
            drawn.find("> help").unwrap() < drawn.find("showing help").unwrap(),
            "{drawn}"
        );
    }

    #[test]
    fn a_message_too_wide_for_the_panel_is_wrapped_and_stays_indented() {
        // 20 columns leaves the panel 16, and the indent leaves the message
        // 14 of those. `wrap` indents what it breaks off again, so a
        // continuation is two columns further in than the message's own start.
        let (tui, session) = bound();
        show_input_message(&tui, &session, "one two three four");

        let drawn = drawn(&tui, 20, 16);
        assert!(drawn.contains("│   one two three"), "{drawn}");
        assert!(drawn.contains("│     four"), "{drawn}");
    }

    #[test]
    fn the_prompt_is_kept_when_there_is_more_to_show_than_room_for_it() {
        // The panel holds five lines; this asks for eight. The prompt is the
        // line the user is typing into, so the top is what gives way.
        let (mut tui, session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        show_input_message(&tui, &session, "one\ntwo\nthree\nfour\nfive\nsix");

        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains("│   one"), "{drawn}");
        assert!(drawn.contains("│   six"), "{drawn}");
        // The cursor is still in the panel, on the prompt which is still drawn.
        let cursor = cursor(&tui, 40, 16).expect("the cursor is shown while typing");
        assert_eq!(cursor.y, 14);
    }

    #[test]
    fn the_cursor_follows_the_prompt_down_the_panel() {
        let (mut tui, _session) = bound();
        let start = cursor(&tui, 40, 16).expect("the cursor is shown while typing");

        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        let moved = cursor(&tui, 40, 16).expect("the cursor is shown while typing");

        // One row for the line which ran, and the column is back at the start
        // of an empty prompt.
        assert_eq!((moved.x, moved.y), (start.x, start.y + 1));
    }

    #[test]
    fn cycling_shows_which_candidate_of_how_many() {
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export", "echo"]));

        let first = drawn(&tui, 40, 16);
        assert!(first.contains("> exit"), "{first}");
        // Against the right edge, just inside the panel's padding.
        assert!(first.contains("1/3 │"), "{first}");

        tui.handle_event(press(KeyCode::Down));
        assert!(drawn(&tui, 40, 16).contains("2/3 │"));

        // Gone once the cycle is over, along with the candidate count it was
        // counting.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!drawn(&tui, 40, 16).contains("2/3"));
    }

    #[test]
    fn the_indicator_is_drawn_on_the_prompt_s_own_row() {
        // It counts the candidate in the prompt, so it has to follow the
        // prompt down the panel rather than stay on the top row.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        tui.complete_with(candidates(&["exit", "export"]));

        let drawn = drawn(&tui, 40, 16);
        let row = drawn
            .lines()
            .find(|line| line.contains("1/2"))
            .expect("the indicator is drawn");
        assert!(row.contains("> exit"), "{drawn}");
    }

    #[test]
    fn cycling_hides_the_cursor() {
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export"]));
        assert_eq!(cursor(&tui, 40, 16), None);

        // Back once the prompt is the user's own text again.
        tui.handle_event(press(KeyCode::Esc));
        assert!(cursor(&tui, 40, 16).is_some());
    }

    #[test]
    fn the_indicator_fits_a_terminal_too_narrow_for_it() {
        // The indicator is placed from the right edge inwards, so a screen
        // narrower than it must not push it off the left one.
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export"]));

        for width in [1, 2, 3, 4, 5, 40] {
            drawn(&tui, width, 16);
        }
    }

    #[test]
    fn drawing_survives_a_terminal_too_small_for_the_layout() {
        // Every panel is squeezed to nothing at some point on the way down, and
        // the cursor still has to land somewhere inside the screen.
        let mut tui = tui();
        tui.set_input("a long command line".to_owned());

        let side_bar = (
            // Longer than the panel is wide, so the title is squeezed too.
            "a long side bar title".to_owned(),
            "side bar text".to_owned(),
        );
        for side_bar in [None, Some(side_bar)] {
            tui.shown.borrow_mut().side_bar = side_bar;
            for width in [1, 2, 10, 40] {
                for height in [1, 3, 8, 16] {
                    drawn(&tui, width, height);
                }
            }
        }
    }
}
