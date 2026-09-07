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
//! │                               │ (25%,    │
//! │                               │ optional)│
//! ├───────────────────────────────┴──────────┤
//! │ command input                  5 lines   │
//! └──────────────────────────────────────────┘
//! ```
//!
//! The command input is the only area which takes keyboard input; everything
//! else is driven from there.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers,
};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::session::{Session, View, ViewState};

/// Height of the status bar, in lines, borders included.
const STATUS_BAR_HEIGHT: u16 = 3;

/// Height of the command input panel, in lines, borders included.
const INPUT_HEIGHT: u16 = 5;

/// Width of the side panel, as a percentage of the screen width.
const SIDE_PANEL_PERCENT: u16 = 25;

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
    /// The completion being cycled through, while one is; see [`Cycle`].
    cycle: Option<Cycle>,
    /// Whether the side panel is shown alongside the main panel.
    side_panel: bool,
    /// Set when the user asks to quit, which ends the event loop.
    quit: bool,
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
        Tui {
            session,
            input: String::new(),
            cursor: 0,
            cycle: None,
            side_panel: false,
            quit: false,
        }
    }

    /// The session, locked.
    fn session(&self) -> MutexGuard<'_, Session> {
        // A poisoned lock means something already panicked while holding the
        // session; there is nothing useful left to display either way.
        self.session.lock().expect("session lock poisoned")
    }

    /// Draw, wait for an event, repeat, until the user quits.
    fn event_loop(&mut self, mut terminal: DefaultTerminal) -> io::Result<()> {
        while !self.quit {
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

    /// Show or hide the side panel.
    #[allow(dead_code, reason = "no key is bound to this yet")]
    fn toggle_side_panel(&mut self) {
        self.side_panel = !self.side_panel;
    }

    fn draw(&self, frame: &mut Frame) {
        let screen = Screen::new(frame.area(), self.side_panel);

        // Placeholder contents; the panels have nothing to show yet.
        frame.render_widget(Block::bordered().title("status"), screen.status_bar);
        frame.render_widget(Block::bordered().title("main"), screen.main_panel);
        if let Some(area) = screen.side_panel {
            frame.render_widget(Block::bordered().title("side"), area);
        }

        self.draw_input(frame, screen.input);
    }

    fn draw_input(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered().title("command");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(Paragraph::new(format!("{PROMPT}{}", self.input)), inner);

        if inner.is_empty() {
            return;
        }

        if let Some(cycle) = &self.cycle {
            // Which candidate of how many, against the right edge and drawn
            // last so that a long candidate runs under it rather than over it.
            let indicator = format!("{}/{}", cycle.index + 1, cycle.candidates.len());
            let width = u16::try_from(indicator.chars().count())
                .unwrap_or(u16::MAX)
                .min(inner.width);
            let area = Rect::new(inner.right() - width, inner.y, width, 1);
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
        frame.set_cursor_position((x, inner.y));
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

        // A command ends the program by setting the session's terminate flag
        // rather than by telling the key which ran it, so the loop has to ask.
        let terminated = self.session().terminated();
        self.quit |= terminated;
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            // The session records the exit as well, so anything watching it --
            // a session file, another view -- sees the same ending as ctrl-c
            // does through the `exit` command.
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
    fn invalidate(&self, _state: &ViewState) {
        // Nothing to do: the event loop redraws everything on every pass, so
        // there is no cached rendering here to throw away.
        // todo draw from the state rather than from placeholders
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

/// Where each part of the TUI is drawn, for one size of terminal.
///
/// The status bar and the command input are fixed height and full width; the
/// main panel takes whatever is left, either alone or beside the side panel.
struct Screen {
    status_bar: Rect,
    main_panel: Rect,
    /// `None` while the side panel is hidden.
    side_panel: Option<Rect>,
    input: Rect,
}

impl Screen {
    fn new(area: Rect, side_panel: bool) -> Screen {
        let [status_bar, body, input] = Layout::vertical([
            Constraint::Length(STATUS_BAR_HEIGHT),
            Constraint::Fill(1),
            Constraint::Length(INPUT_HEIGHT),
        ])
        .areas(area);

        let (main_panel, side_panel) = if side_panel {
            // The side panel gets its exact share and the main panel the rest,
            // so the two always add back up to the full width.
            let [main, side] = Layout::horizontal([
                Constraint::Fill(1),
                Constraint::Percentage(SIDE_PANEL_PERCENT),
            ])
            .areas(body);
            (main, Some(side))
        } else {
            (body, None)
        };

        Screen {
            status_bar,
            main_panel,
            side_panel,
            input,
        }
    }
}

#[cfg(test)]
mod tests {

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;

    use std::panic::{self, AssertUnwindSafe};

    use super::*;
    use crate::cmd::HelpSidebar;

    fn screen(width: u16, height: u16, side_panel: bool) -> Screen {
        Screen::new(Rect::new(0, 0, width, height), side_panel)
    }

    /// A key press with no modifiers.
    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// The quit key.
    fn ctrl_c() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    /// A [`Tui`] over an empty session, and that session, so a test can look at
    /// both sides of the seam.
    fn bound() -> (Tui, Arc<Mutex<Session>>) {
        let session = Arc::new(Mutex::new(Session::stub()));
        (Tui::new(Arc::clone(&session)), session)
    }

    /// A [`Tui`] over an empty session, for the tests which never look at it.
    fn tui() -> Tui {
        bound().0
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

    /// Check that something reached [`Session::handle_input`], rather than
    /// returning.
    ///
    /// That method runs the line through [`crate::cmd::parse`], which is still
    /// `todo!()`, so the panic is all a test can see of the key bound to it;
    /// catching it leaves the [`Tui`] to be checked for what happened on the
    /// way there.
    fn reaches_the_session(f: impl FnOnce()) {
        assert!(
            panic::catch_unwind(AssertUnwindSafe(f)).is_err(),
            "expected the session to be reached"
        );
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
    fn the_bars_are_full_width_and_the_main_panel_takes_the_rest() {
        let screen = screen(80, 24, false);

        assert_eq!(screen.status_bar, Rect::new(0, 0, 80, STATUS_BAR_HEIGHT));
        assert_eq!(screen.input, Rect::new(0, 19, 80, INPUT_HEIGHT));
        assert_eq!(screen.main_panel, Rect::new(0, 3, 80, 16));
        assert_eq!(screen.side_panel, None);
    }

    #[test]
    fn the_side_panel_takes_a_quarter_of_the_width_on_the_right() {
        let with_side = screen(80, 24, true);
        let without = screen(80, 24, false);

        assert_eq!(with_side.main_panel, Rect::new(0, 3, 60, 16));
        assert_eq!(with_side.side_panel, Some(Rect::new(60, 3, 20, 16)));
        // Only the width of the body is affected.
        assert_eq!(with_side.status_bar, without.status_bar);
        assert_eq!(with_side.input, without.input);
    }

    #[test]
    fn the_panels_cover_the_body_exactly() {
        // Widths which do not divide by four, so the two panels have to agree
        // on where the rounding went.
        for width in [1, 2, 3, 7, 79, 81] {
            let screen = screen(width, 24, true);
            let side = screen.side_panel.unwrap();

            assert_eq!(screen.main_panel.x, 0);
            assert_eq!(screen.main_panel.right(), side.x, "width {width}");
            assert_eq!(side.right(), width, "width {width}");
        }
    }

    #[test]
    fn the_areas_stack_without_gaps_or_overlap() {
        let screen = screen(80, 24, true);

        assert_eq!(screen.status_bar.bottom(), screen.main_panel.y);
        assert_eq!(screen.main_panel.bottom(), screen.input.y);
        assert_eq!(screen.input.bottom(), 24);
        assert_eq!(screen.main_panel.height, screen.side_panel.unwrap().height);
    }

    #[test]
    fn the_bars_keep_their_height_and_the_main_panel_gives_way() {
        // Exactly enough room for the two bars and nothing else.
        let screen = screen(80, STATUS_BAR_HEIGHT + INPUT_HEIGHT, false);

        assert_eq!(screen.status_bar.height, STATUS_BAR_HEIGHT);
        assert_eq!(screen.input.height, INPUT_HEIGHT);
        assert_eq!(screen.main_panel.height, 0);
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
        assert!(!tui.quit);
        assert!(!tui.side_panel);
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
        let mut tui = tui();
        type_str(&mut tui, "help");

        reaches_the_session(|| tui.handle_event(press(KeyCode::Enter)));

        // Cleared before the session sees the line, so a redraw from inside
        // `handle_input` shows the next prompt rather than the line running.
        assert_eq!(tui.input, "");
        assert_eq!(tui.cursor, 0);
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
        session
            .lock()
            .unwrap()
            .show_sidebar(Box::new(HelpSidebar::new()));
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
        session
            .lock()
            .unwrap()
            .show_sidebar(Box::new(HelpSidebar::new()));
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

        assert!(tui.quit);
        // The `c` is not also typed into the command input.
        assert_eq!(tui.input, "");
    }

    #[test]
    fn a_terminated_session_ends_the_loop() {
        // The `exit` command sets the flag and nothing else, so the loop only
        // finds out by asking the session after the event which ran it.
        let (mut tui, session) = bound();
        session.lock().unwrap().exit();
        assert!(!tui.quit);

        tui.handle_event(press(KeyCode::Char('a')));
        assert!(tui.quit);
    }

    #[test]
    fn an_event_which_does_nothing_does_not_quit() {
        // The terminate check runs after every event, including the ones no key
        // is bound to, so it has to read the session rather than assume.
        let (mut tui, _session) = bound();
        tui.handle_event(press(KeyCode::F(2)));
        tui.handle_event(Event::Resize(10, 10));

        assert!(!tui.quit);
    }

    #[test]
    fn ctrl_c_tells_the_session_to_exit() {
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_c());

        assert!(tui.quit);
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
        assert!(!tui.quit);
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
    fn the_side_panel_can_be_shown_and_hidden() {
        let mut tui = tui();
        assert!(!tui.side_panel);

        tui.toggle_side_panel();
        assert!(tui.side_panel);
        tui.toggle_side_panel();
        assert!(!tui.side_panel);
    }

    #[test]
    fn drawing_shows_every_panel() {
        let mut tui = tui();
        let full_width = drawn(&tui, 40, 16);
        assert!(full_width.contains("status"), "{full_width}");
        assert!(full_width.contains("main"), "{full_width}");
        assert!(full_width.contains("command"), "{full_width}");
        assert!(!full_width.contains("side"), "{full_width}");

        tui.toggle_side_panel();
        let with_side = drawn(&tui, 40, 16);
        assert!(with_side.contains("side"), "{with_side}");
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

    #[test]
    fn cycling_shows_which_candidate_of_how_many() {
        let mut tui = tui();
        tui.complete_with(candidates(&["exit", "export", "echo"]));

        let first = drawn(&tui, 40, 16);
        assert!(first.contains("> exit"), "{first}");
        // Against the right edge, just inside the border.
        assert!(first.contains("1/3│"), "{first}");

        tui.handle_event(press(KeyCode::Down));
        assert!(drawn(&tui, 40, 16).contains("2/3│"));

        // Gone once the cycle is over, along with the candidate count it was
        // counting.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!drawn(&tui, 40, 16).contains("2/3"));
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

        for side_panel in [false, true] {
            tui.side_panel = side_panel;
            for width in [1, 2, 10, 40] {
                for height in [1, 3, 8, 16] {
                    drawn(&tui, width, height);
                }
            }
        }
    }
}
