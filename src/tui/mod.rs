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
//! Exactly one of the main panel, the side panel and the command input has the
//! focus, and the keys go to that one; see [`Focus`]. The command input starts
//! with it, since typing a command is what the other panels are driven from.

use std::cell::{Cell, RefCell};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard};

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::supports_keyboard_enhancement;
use ratatui::layout::{Constraint, Margin, Rect};
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState, Table, TableState,
};
use ratatui::{DefaultTerminal, Frame};

use crate::display::{self, Data};
use crate::session::{Completion, Session, View, ViewState};

mod screen;
mod wrap;

use screen::{Screen, panel_block, panel_title};
use wrap::wrap;

/// The prompt drawn at the start of the command input.
const PROMPT: &str = "> ";

/// The columns left blank between one table column and the next.
const COLUMN_GAP: u16 = 2;

/// Which rows of a table are on show, for the panel's bottom border, or
/// `None` when there is no row to name.
///
/// Counted from one, and inclusive at both ends: this is read against the rows
/// on the screen, not used to index anything.
fn scroll_label(offset: usize, visible: u16, total: usize) -> Option<String> {
    if total == 0 {
        return None;
    }

    // At least the row at the offset, however little room the panel has: a
    // label which counted backwards would be worse than none.
    let last = offset
        .saturating_add(usize::from(visible))
        .clamp(offset + 1, total);

    Some(format!(" {}-{} of {} ", offset + 1, last, total))
}

/// How wide to draw each of a table's columns, in the width the panel has.
///
/// Every column asks for the widest thing in it, header included. When they do
/// not all fit, no column is cut to less than the widest one which does: the
/// same cap is put on all of them and lowered until the table fits, so the
/// columns which lose room are the ones with most of it.
///
/// A table too wide even then -- more columns than the panel has columns -- is
/// left to the renderer, which cuts it off at the right edge.
fn column_widths(table: &display::Table, width: u16) -> impl Iterator<Item = u16> {
    let mut natural: Vec<u16> = table
        .headers
        .iter()
        .map(|header| text_width(header))
        .collect();
    for row in &table.rows {
        // A row longer than the header row has no column to be drawn in, so
        // the cells past the end are not measured either.
        for (width, cell) in natural.iter_mut().zip(row) {
            *width = (*width).max(text_width(cell));
        }
    }

    let gaps = COLUMN_GAP.saturating_mul(natural.len().saturating_sub(1) as u16);
    let room = u32::from(width.saturating_sub(gaps));
    let total = |cap: u16| {
        natural
            .iter()
            .map(|w| u32::from((*w).min(cap)))
            .sum::<u32>()
    };

    let mut cap = natural.iter().copied().max().unwrap_or(0);
    while cap > 1 && total(cap) > room {
        cap -= 1;
    }

    natural.into_iter().map(move |w| w.min(cap))
}

/// The columns a cell takes, counted as the wrapping and the cursor count
/// them: one per character.
fn text_width(text: &str) -> u16 {
    u16::try_from(text.chars().count()).unwrap_or(u16::MAX)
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
    /// How many characters at the end of the prompt are a placeholder --
    /// text the session put there to say what belongs in that spot, such as
    /// `<TERM?>` -- rather than anything the user typed. Zero when there is
    /// none.
    ///
    /// It is drawn as selected text and dropped by the next keystroke, so
    /// what it says never reaches the line which runs.
    placeholder: usize,
    /// Whether the space at the end of the prompt was put there by a
    /// completion rather than typed.
    ///
    /// A completion which finishes a word leaves a space after it, ready for
    /// what comes next. If what comes next is a space of the user's own, or
    /// the punctuation which goes straight after a word, that space is one
    /// too many and is taken back. It belongs to the completion for one
    /// keystroke only, which is how long it takes for the line to be the
    /// user's again.
    completed_space: bool,
    /// Which panel the keys go to; see [`Focus`].
    focus: Focus,
    /// The first row of the main panel's table which is drawn: what the up and
    /// down keys move.
    scroll: usize,
    /// How many rows of the table the last frame had room for, the header's
    /// row not counted.
    ///
    /// Kept so that scrolling can stop with the last row at the foot of the
    /// panel rather than run on into empty rows. Only drawing knows how tall
    /// the panel is, and a frame is drawn before every key is read, so what it
    /// leaves here is what the next key press works from.
    body_height: Cell<u16>,
    /// The first line of the side panel's text which is drawn: what the up and
    /// down keys move while that panel has the focus.
    scroll_side: usize,
    /// How many lines the side panel's text came to once wrapped, and how many
    /// rows the last frame had room for.
    ///
    /// Kept for the same reason as [`Tui::body_height`], and in a pair because
    /// the wrapping is the drawing's too: how many lines there are to scroll
    /// through depends on how wide the panel was when they were wrapped.
    side_extent: Cell<(usize, u16)>,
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
#[derive(Debug, Clone, Default)]
struct Shown {
    /// The main panel's text.
    content: crate::display::Data,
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
    /// How many rows the main panel has to show, which is none unless it is
    /// showing a table.
    fn rows(&self) -> usize {
        match &self.content {
            Data::Table(table) => table.rows.len(),
            Data::None => 0,
        }
    }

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

/// The byte the `n`th character of `text` starts at, or the end of it.
///
/// Positions in the prompt are counted in characters, the way the cursor
/// moves through it; slicing the line needs bytes.
fn byte_at(text: &str, n: usize) -> usize {
    text.char_indices()
        .nth(n)
        .map_or(text.len(), |(byte, _)| byte)
}

/// Which panel the user's keys go to.
///
/// The variants are in the order the panels are drawn around the screen -- the
/// main panel on the left, the side panel on the right of it, the command
/// input along the bottom -- so stepping forwards through them is stepping
/// clockwise.
///
/// The status bar is not here: it shows what the session has to say and takes
/// nothing back, so a focus which stopped there would be a step which did
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Focus {
    Main,
    Side,
    Input,
}

impl Focus {
    /// The panels which can hold the focus, clockwise, given whether the side
    /// panel is on the screen.
    ///
    /// A panel which is not drawn is not in the ring: the focus would be on
    /// something the user cannot see.
    fn ring(side_panel: bool) -> &'static [Focus] {
        if side_panel {
            &[Focus::Main, Focus::Side, Focus::Input]
        } else {
            &[Focus::Main, Focus::Input]
        }
    }
}

/// How far one press of a scrolling key moves the main panel.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Scroll {
    Up,
    Down,
    /// A whole panel's worth of rows, so that the row after the last one on
    /// show becomes the first: nothing is stepped over, and nothing is read
    /// twice.
    PageUp,
    PageDown,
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
    /// Every candidate, in the order the session gave them, the line as it
    /// stands first. Never fewer than two -- a list of only that line is
    /// nothing to cycle through.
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
            placeholder: 0,
            completed_space: false,
            // The command input: the panel everything else is driven from, and
            // the one a user who has not asked for anything else wants.
            focus: Focus::Input,
            scroll: 0,
            scroll_side: 0,
            side_extent: Cell::new((0, 0)),
            body_height: Cell::new(0),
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

    /// Act on what the session found: cycle through a list of lines, stand a
    /// placeholder in the prompt, or leave the prompt alone.
    ///
    /// The first candidate of a list is the line as it stands, which the
    /// prompt is showing already, so the cycle opens on the one after it --
    /// the first real completion -- and a list of only that one holds nothing
    /// to show. Cycling still walks over it, so tab comes back round to what
    /// was typed without the user having to leave the cycle to get there.
    ///
    /// A placeholder is not one of several, so there is nothing to cycle
    /// through and nothing to accept: it goes into the prompt as it stands,
    /// with the part the user has to write over marked as selected.
    ///
    /// Split from [`Tui::complete`] so the tests can supply completions
    /// without a session which can produce them.
    fn complete_with(&mut self, completion: Completion) {
        match completion {
            // Nothing to offer, which is what an empty list would say too.
            Completion::None => {}
            Completion::Suggestions(candidates) => {
                if candidates.len() < 2 {
                    return;
                }

                self.cycle = Some(Cycle {
                    original: self.input.clone(),
                    candidates,
                    index: 1,
                });
                self.show_candidate();
            }
            Completion::Placeholder(line, len) => {
                self.set_input(line);
                // Counted off the end, since the placeholder is what was put
                // after what the user typed, and the cursor goes in front of
                // it: that is where their own text will land.
                self.placeholder = len.min(self.input.chars().count());
                self.cursor = byte_at(&self.input, self.input.chars().count() - self.placeholder);
            }
        }
    }

    /// Drop the placeholder from the prompt, leaving the line the user typed.
    ///
    /// The placeholder stands in the prompt only until the next keystroke,
    /// which replaces it: typing puts the character where it was, and enter
    /// runs the line without it. Nothing else in the prompt moves, since a
    /// placeholder is only ever put at the end.
    fn clear_placeholder(&mut self) {
        if self.placeholder == 0 {
            return;
        }

        // The cursor was left at the front of the placeholder, which is where
        // the line has to be cut.
        self.input.truncate(self.cursor);
        self.placeholder = 0;
    }

    /// Put the candidate the cycle has reached into the prompt.
    fn show_candidate(&mut self) {
        if let Some(cycle) = &self.cycle {
            let shown = cycle.candidates[cycle.index].clone();
            // A candidate which finishes a word ends in a space, which is the
            // completion's until the user types. The first candidate is the
            // line as it was typed rather than a completion of it, so a space
            // at the end of that one is the user's own.
            self.completed_space = cycle.index != 0 && shown.ends_with(' ');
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
            self.completed_space = false;
            self.set_input(cycle.original);
        }
    }

    /// Move the focus one panel round the screen, clockwise or back.
    ///
    /// The ring is read fresh each time, since the side panel comes and goes:
    /// a focus which is no longer in it -- the side bar closed while it held
    /// the focus -- starts again from the front rather than being stepped on
    /// from nowhere.
    fn shift_focus(&mut self, clockwise: bool) {
        let ring = Focus::ring(self.shown.borrow().side_bar.is_some());
        let index = ring.iter().position(|f| *f == self.focus).unwrap_or(0);
        // Stepping back is `+ len - 1` rather than `- 1`, which would underflow
        // at the first panel instead of wrapping to the last.
        let step = if clockwise { 1 } else { ring.len() - 1 };
        self.focus = ring[(index + step) % ring.len()];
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
        self.draw_main(frame, screen.main_panel, &shown.content);
        // The side panel is labelled, since what is in it changes: the label is
        // the controller's own title, so a side bar names itself.
        if let Some((area, (title, text))) = screen.side_panel.zip(shown.side_bar.as_ref()) {
            // Wrapped here rather than by the controller, which never learns
            // how wide the panel it fills is, and rather than by `Paragraph`,
            // whose own wrapping has no hanging indent to offer. The block
            // has already taken its border and padding out of `inner`, so
            // that width is the columns the text really gets.
            let block = panel_block().title(panel_title(title, self.focus == Focus::Side));
            let inner = block.inner(area);
            let text = wrap(text, inner.width);
            let lines = text.lines().count();
            self.side_extent.set((lines, inner.height));

            // Clamped again here, and not only where the keys move it: the
            // side bar can be replaced by a shorter one while the scroll stays
            // where it was, which would otherwise leave the panel empty.
            let offset = self.scroll_side.min(lines.saturating_sub(1));
            let offset = u16::try_from(offset).unwrap_or(u16::MAX);
            frame.render_widget(Paragraph::new(text).block(block).scroll((offset, 0)), area);
        }

        self.draw_input(frame, screen.input);
    }

    /// Draw whatever the session has rendered into the main panel.
    fn draw_main(&self, frame: &mut Frame, area: Rect, content: &Data) {
        match content {
            Data::Table(table) => self.draw_table(frame, area, table),
            Data::None => {
                self.body_height.set(0);
                frame.render_widget(self.main_block(), area);
            }
        }
    }

    /// The main panel's block. Untitled -- it is what the screen is for, and a
    /// label would only spend part of the border saying so -- so its border
    /// carries the focus marks and nothing else.
    fn main_block(&self) -> Block<'static> {
        panel_block().title(panel_title("", self.focus == Focus::Main))
    }

    /// Draw a table, with its header held still above the rows the scroll has
    /// reached, and both marks of where in it those rows are.
    fn draw_table(&self, frame: &mut Frame, area: Rect, table: &display::Table) {
        let block = self.main_block();
        let inner = block.inner(area);
        // One row of the panel goes to the header, which is drawn in place of
        // the first row rather than above the panel: what is left is the body.
        let visible = inner.height.saturating_sub(1);
        self.body_height.set(visible);

        // Clamped again here, and not only where the keys move it: the content
        // can be replaced by a shorter table while the scroll stays where it
        // was, which would otherwise leave the panel empty.
        let total = table.rows.len();
        let offset = self.scroll.min(total.saturating_sub(1));

        // Which rows are on show, in the bottom border: the bar beside them
        // says how far down the table they are, and this says which they are
        // and how many there are in all.
        let block = match scroll_label(offset, visible, total) {
            Some(label) => block.title_bottom(Line::from(label).right_aligned()),
            None => block,
        };
        frame.render_widget(block, area);

        if inner.is_empty() {
            return;
        }

        let widths = column_widths(table, inner.width).map(Constraint::Length);
        let header = Row::new(table.headers.iter().map(String::as_str)).bold();
        let rows = table
            .rows
            .iter()
            .map(|row| Row::new(row.iter().map(String::as_str)));

        let mut state = TableState::new().with_offset(offset);
        frame.render_stateful_widget(
            Table::new(rows, widths)
                .header(header)
                .column_spacing(COLUMN_GAP),
            inner,
            &mut state,
        );

        // Only when there is something to scroll: a bar which fills its whole
        // track says nothing, and would draw a track down a panel which is
        // showing everything it has.
        if total > usize::from(visible) {
            // Drawn into the right border, inset a row at each end so that the
            // corners and the label along the bottom are left alone.
            let mut state = ScrollbarState::new(total)
                .position(offset)
                .viewport_content_length(usize::from(visible));
            frame.render_stateful_widget(
                Scrollbar::new(ScrollbarOrientation::VerticalRight)
                    .begin_symbol(None)
                    .end_symbol(None),
                area.inner(Margin::new(0, 1)),
                &mut state,
            );
        }
    }

    /// Move the main panel up or down, as far as the table allows.
    fn scroll_main(&mut self, by: Scroll) {
        // A page is what the last frame had room for; a panel too short for
        // even one row still moves by one, or the keys would do nothing at all.
        let visible = usize::from(self.body_height.get()).max(1);
        let (down, step) = match by {
            Scroll::Up => (false, 1),
            Scroll::Down => (true, 1),
            Scroll::PageUp => (false, visible),
            Scroll::PageDown => (true, visible),
        };

        if !down {
            self.scroll = self.scroll.saturating_sub(step);
            return;
        }

        // Down stops with the last row at the foot of the panel: scrolling on
        // into rows which are not there would only empty the panel.
        let rows = self.shown.borrow().rows();
        self.scroll = self
            .scroll
            .saturating_add(step)
            .min(rows.saturating_sub(visible));
    }

    /// Move the side panel up or down, as far as its text allows.
    ///
    /// Only by a line at a time: the panel holds what a side bar has to say
    /// rather than a list to page through.
    fn scroll_side(&mut self, down: bool) {
        if !down {
            self.scroll_side = self.scroll_side.saturating_sub(1);
            return;
        }

        // Down stops with the last line at the foot of the panel, as the main
        // panel's does: scrolling on into lines which are not there would only
        // empty the panel.
        let (lines, height) = self.side_extent.get();
        self.scroll_side = self
            .scroll_side
            .saturating_add(1)
            .min(lines.saturating_sub(usize::from(height)));
    }

    fn draw_input(&self, frame: &mut Frame, area: Rect) {
        // Untitled, like the main panel: the prompt inside it already says what
        // it is, so the border carries the focus marks alone.
        let block = panel_block().title(panel_title("", self.focus == Focus::Input));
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
        let mut text: Vec<Line> = lines[hidden..].iter().map(Line::raw).collect();
        // A placeholder is drawn as selected text, which is what says it is
        // there to be written over rather than to be kept. It is at the end
        // of the prompt, which is the last line and the only one never
        // wrapped, so the split is a count back from the end of it.
        if self.placeholder > 0
            && let Some(line) = lines.last()
            && let Some(last) = text.last_mut()
        {
            let split = byte_at(line, line.chars().count() - self.placeholder);
            *last = Line::from(vec![
                Span::raw(&line[..split]),
                Span::raw(&line[split..]).reversed(),
            ]);
        }
        frame.render_widget(Paragraph::new(text), inner);

        let y = inner.y.saturating_add(prompt_row).min(inner.bottom() - 1);

        if let Some(cycle) = &self.cycle {
            // Which candidate of how many, against the right edge of the
            // prompt's own row and drawn last, so that a long candidate runs
            // under it rather than over it.
            let index = if cycle.index == 0 {
                cycle.candidates.len()
            } else {
                cycle.index
            };
            let indicator = format!("{}/{}", index, cycle.candidates.len());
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

        // Nor while a placeholder is selected. The cursor would sit on the
        // first character of the selection and invert it back, leaving one
        // character of the placeholder drawn the other way round from the
        // rest of it; the selection already says where what is typed will go.
        if self.placeholder > 0 {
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
                self.clear_placeholder();
                self.completed_space = false;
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
        drop(session);

        // A panel which has gone cannot keep the focus: the side bar can be
        // closed by the very key aimed at it, and by a command as well. Read
        // after the state is taken, since that is what says the panel has gone.
        if self.shown.borrow().side_bar.is_none() {
            if self.focus == Focus::Side {
                self.focus = Focus::Input;
            }
            // The next side bar is a fresh piece of text, and starts at the top
            // of it rather than wherever the last one was left.
            self.scroll_side = 0;
        }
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

        // Ctrl and tab move the focus round the screen, which is the one thing
        // besides quitting which is not the focused panel's to handle.
        // Terminals send shift-tab as `BackTab`, so ctrl-shift-tab arrives as
        // `BackTab` with ctrl still on it.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Tab => return self.shift_focus(true),
                KeyCode::BackTab => return self.shift_focus(false),
                _ => {}
            }
        }

        // Modified keys are left alone, to keep them free for commands bound
        // later -- including during a cycle, so that a chord aimed at a command
        // yet to exist does not end one.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }

        // Esc is the way back out of wherever the user has got to: it closes
        // the side bar, which is what the status bar says it does, and it hands
        // the focus back to the command input from any panel, so that typing a
        // command is always one key away. The command input has a use of its
        // own for it -- giving up on a cycle -- so it is only taken here when
        // the focus is elsewhere.
        if key.code == KeyCode::Esc && self.focus != Focus::Input {
            self.focus = Focus::Input;
            self.session().close();
            return;
        }

        match self.focus {
            Focus::Input => self.handle_input_key(key),
            Focus::Main => match key.code {
                KeyCode::Up => self.scroll_main(Scroll::Up),
                KeyCode::Down => self.scroll_main(Scroll::Down),
                KeyCode::PageUp => self.scroll_main(Scroll::PageUp),
                KeyCode::PageDown => self.scroll_main(Scroll::PageDown),
                _ => {}
            },
            // The arrows are all the side panel takes: `SidebarController` has
            // an `on_press` for the rest, but nothing calls it yet.
            Focus::Side => match key.code {
                KeyCode::Up => self.scroll_side(false),
                KeyCode::Down => self.scroll_side(true),
                _ => {}
            },
        }
    }

    /// Handle a key while the command input has the focus: everything which
    /// types, edits, completes or runs the line.
    fn handle_input_key(&mut self, key: KeyEvent) {
        // A placeholder is the session's text rather than the user's, and it
        // lasts until the next key: the keys which put something in the line
        // put it where the placeholder was, and the ones which do not leave
        // the line the user typed. Either way it goes before the key is
        // handled, so nothing has to know it was there.
        self.clear_placeholder();

        // While cycling, tab and the arrows walk the candidates and esc gives
        // up on them; every other key takes the candidate on show and then
        // does what it always does, so cycling never swallows a keystroke.
        //
        // Tab is the key which started the cycle, so it is the one the user
        // presses again to see the next candidate. Without it here it would
        // take the candidate on show and then ask the session to complete
        // that, which finds nothing to offer -- the list would never get past
        // its first entry.
        if self.cycle.is_some() {
            match key.code {
                KeyCode::Up | KeyCode::BackTab => {
                    self.step_cycle(false);
                    return;
                }
                KeyCode::Down | KeyCode::Tab => {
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

        // The space a completion left at the end of the prompt is only the
        // completion's until the next key, whatever that key turns out to be.
        let completed_space = std::mem::take(&mut self.completed_space);

        match key.code {
            KeyCode::Char(c) => {
                // The characters which follow a word directly: another space
                // would be a second one, and punctuation goes tight against
                // the word it separates or closes.
                if completed_space
                    && matches!(c, ' ' | ',' | ':' | ')')
                    && self.cursor == self.input.len()
                    && self.input.ends_with(' ')
                {
                    self.backspace();
                }
                self.insert(c);
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Enter => self.submit(),
            KeyCode::Tab => self.complete(),
            // Esc reaches the session only once nothing here has a use for it:
            // a cycle takes it first, above, and closing the side bar is what
            // is left, as it is from any other panel.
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
    fn run(&mut self) -> Result<(), crate::Error> {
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
                return Err(e.into());
            }
        };

        // Bracketed paste is not part of ratatui's setup. Without it a paste
        // arrives one key event at a time, which is both slow and
        // indistinguishable from typing; a terminal which does not support it
        // simply never sends `Event::Paste`, and pasting still types.
        if let Err(e) = execute!(io::stdout(), EnableBracketedPaste) {
            ratatui::restore();
            return Err(e.into());
        }

        // Ctrl-tab has no encoding in the classic terminal protocol: ctrl and
        // tab arrive as the one byte tab sends on its own, so the key which
        // moves the focus cannot be told from the key which completes a line.
        // The kitty keyboard protocol does encode it, and a terminal which
        // speaks it says so when asked. One which does not is left as it is --
        // the focus keys are then the only thing missing, which is no reason
        // not to start.
        let enhanced = supports_keyboard_enhancement().unwrap_or(false);
        if enhanced
            && let Err(e) = execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )
        {
            let _ = execute!(io::stdout(), DisableBracketedPaste);
            ratatui::restore();
            return Err(e.into());
        }

        let result = self.event_loop(terminal);
        // Undone before `restore`, and separately from it: ratatui's panic
        // hook knows about neither of these, so leaving either on would outlive
        // us and confuse whatever reads the terminal next.
        if enhanced {
            let _ = execute!(io::stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();

        result?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::layout::Position;
    use ratatui::style::Modifier;

    use super::*;
    use crate::model::Model;
    use crate::session::SidebarController;

    /// The scrollbar's thumb, as ratatui draws it: what the tests look for to
    /// tell a bar which is there from one which is not.
    const THUMB: &str = "\u{2588}";

    /// A key press with no modifiers.
    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// The quit key.
    fn ctrl_c() -> Event {
        Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))
    }

    /// The key which moves the focus one panel clockwise, or back.
    fn ctrl_tab(clockwise: bool) -> Event {
        let code = if clockwise {
            KeyCode::Tab
        } else {
            KeyCode::BackTab
        };
        Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL))
    }

    /// A session which has read nothing, as one started with no input files
    /// and no command line.
    fn session() -> Arc<Mutex<Session>> {
        Arc::new(Mutex::new(Session::new(
            crate::InputSource::None,
            Model::new(),
        )))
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

    /// A table to draw, from headers and rows written out as strings.
    fn table(headers: &[&str], rows: &[&[&str]]) -> Data {
        Data::Table(display::Table {
            headers: headers.iter().map(|h| (*h).to_owned()).collect(),
            rows: rows
                .iter()
                .map(|row| row.iter().map(|c| (*c).to_owned()).collect())
                .collect(),
        })
    }

    /// A table of `count` rows, numbered so that a test can tell which of them
    /// the panel is showing.
    fn numbered(count: usize) -> Data {
        let rows: Vec<Vec<String>> = (0..count).map(|i| vec![format!("row{i}")]).collect();
        Data::Table(display::Table {
            headers: vec!["head".to_owned()],
            rows,
        })
    }

    /// Put a table in the main panel, and tell the view, as a command would.
    fn show_content(tui: &Tui, session: &Arc<Mutex<Session>>, content: Data) {
        let mut session = session.lock().unwrap();
        session.set_content(content);
        tui.invalidate(session.view_state());
    }

    /// Put a table written out as strings in the main panel.
    fn show_table(tui: &Tui, session: &Arc<Mutex<Session>>, headers: &[&str], rows: &[&[&str]]) {
        show_content(tui, session, table(headers, rows));
    }

    /// The rows of the main panel, top to bottom, with the borders and the
    /// padding taken off.
    fn main_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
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
    fn side_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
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

    /// Draw a frame and then feed a key press, in the order the event loop
    /// does them.
    ///
    /// Scrolling is clamped against the height of the last frame drawn, so a
    /// key which arrives before anything has been drawn has no panel to go on.
    ///
    /// The focus goes to the main panel, since the scrolling keys reach it
    /// only there; which panel they reach is what
    /// [`the_main_panel_scrolls_only_while_it_has_the_focus`] is about.
    fn press_after_drawing(tui: &mut Tui, code: KeyCode) {
        tui.focus = Focus::Main;
        drawn(tui, 40, 20);
        tui.handle_event(press(code));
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

    /// The same, as the session would hand them over.
    fn suggestions(names: &[&str]) -> Completion {
        Completion::Suggestions(candidates(names))
    }

    /// Draw a [`Tui`] into a terminal of the given size, and give back what it
    /// looks like.
    fn drawn(tui: &Tui, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| tui.draw(frame)).unwrap();
        terminal.backend().to_string()
    }

    /// Draw a [`Tui`], and give back the text drawn as selected: the cells
    /// with the styling a placeholder is marked with, in the order they are
    /// drawn.
    fn selected(tui: &Tui, width: u16, height: u16) -> String {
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
        // End to end, through the session: `he` names `help` and nothing
        // else, so the prompt shows it. The line as it stands is the
        // candidate behind it, which is what the `2/2` counts.
        let mut tui = tui();
        type_str(&mut tui, "he");
        tui.handle_event(press(KeyCode::Tab));

        // With the space a finished command word is followed by, so the
        // cursor is past it and ready for an argument.
        assert_eq!((tui.input.as_str(), tui.cursor), ("help ", 5));
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> help"), "{drawn}");
        assert!(drawn.contains("1/2"), "{drawn}");
    }

    #[test]
    fn tab_shows_the_first_of_several_completions_in_the_prompt() {
        // `s` names both `search` and `sort`. The candidate on show is what
        // says which one the indicator in the corner is counting, so the
        // prompt has to change as the cycle starts -- a count over the line
        // the user typed says nothing at all.
        let mut tui = tui();
        type_str(&mut tui, "s");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!((tui.input.as_str(), tui.cursor), ("search ", 7));
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> search"), "{drawn}");
        // Second of three: the line as it stands is the first.
        assert!(drawn.contains("1/3"), "{drawn}");
    }

    #[test]
    fn tab_walks_the_candidates_once_a_cycle_is_open() {
        // Tab is what opened the cycle, so it is what the user presses again
        // for the next candidate. Taking the one on show and completing that
        // instead would leave the prompt on the first of them whatever they
        // pressed.
        let mut tui = tui();
        type_str(&mut tui, "s");
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.input, "search ");

        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.input, "sort ");
        // Round through the line as it stands, as the arrows go.
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.input, "s");
        assert!(tui.cycle.is_some());
    }

    #[test]
    fn shift_tab_walks_the_candidates_backwards() {
        // The other way round the list, for the candidate which has just gone
        // past. Shift is not one of the modifiers which are left alone, so it
        // arrives here as a key of its own.
        let mut tui = tui();
        type_str(&mut tui, "s");
        tui.handle_event(press(KeyCode::Tab));

        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.input, "s");
        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.input, "sort ");
    }

    #[test]
    fn the_space_a_completion_left_is_taken_back_by_what_follows_a_word() {
        // The completion put the space there ready for the next argument, so
        // a space of the user's own would be a second one.
        let mut spaced = tui();
        type_str(&mut spaced, "so");
        spaced.complete_with(suggestions(&["so", "sort "]));
        assert_eq!(spaced.input, "sort ");
        type_str(&mut spaced, " ");
        assert_eq!((spaced.input.as_str(), spaced.cursor), ("sort ", 5));

        // The punctuation which separates or closes arguments goes straight
        // against the word rather than a space away from it.
        for (c, expected) in [(',', "sort,"), (':', "sort:"), (')', "sort)")] {
            let mut punctuated = tui();
            type_str(&mut punctuated, "so");
            punctuated.complete_with(suggestions(&["so", "sort "]));
            punctuated.handle_event(press(KeyCode::Char(c)));
            assert_eq!(punctuated.input, expected);
        }
    }

    #[test]
    fn a_space_the_user_typed_is_left_where_it_is() {
        // Only the completion's own space is taken back: a space the user
        // typed is part of the line, and a second one after it is theirs too.
        let mut own = tui();
        type_str(&mut own, "sort ");
        type_str(&mut own, ",");
        assert_eq!(own.input, "sort ,");

        // The space belongs to the completion for one keystroke: a letter
        // after it makes the rest of the line the user's again.
        let mut typed_on = tui();
        typed_on.complete_with(suggestions(&["so", "sort "]));
        type_str(&mut typed_on, "a,");
        assert_eq!(typed_on.input, "sort a,");

        // And the first candidate is the line as it was typed, so the space
        // at the end of that one is not the completion's to take back.
        let mut cycled = tui();
        type_str(&mut cycled, "sort ");
        cycled.complete_with(suggestions(&["sort ", "sort time "]));
        cycled.handle_event(press(KeyCode::Tab));
        assert_eq!(cycled.input, "sort ");
        cycled.handle_event(press(KeyCode::Char(',')));
        assert_eq!(cycled.input, "sort ,");
    }

    #[test]
    fn nothing_to_complete_leaves_the_prompt_alone() {
        // `Completion::None` is a list with nothing in it by another name:
        // the prompt keeps what was typed, and there is nothing to cycle.
        let mut tui = tui();
        type_str(&mut tui, "xyz");
        tui.complete_with(Completion::None);

        assert_eq!((tui.input.as_str(), tui.cursor), ("xyz", 3));
        assert!(tui.cycle.is_none());
        assert_eq!(tui.placeholder, 0);
    }

    #[test]
    fn a_placeholder_stands_in_the_prompt_as_selected_text() {
        // End to end: `search` takes free text, which there is nothing to
        // offer a list of, so what the session sends is a placeholder saying
        // what belongs there.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!(tui.input, "search <TERM?>");
        // Selected, every character of it: the cursor is hidden while it is
        // shown, rather than sitting on its first character and inverting
        // that one back.
        assert_eq!(selected(&tui, 40, 16), "<TERM?>");
        assert_eq!(cursor(&tui, 40, 16), None);
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> search <TERM?>"), "{drawn}");
        // The prompt still knows where what is typed will go, which is in
        // front of the selection rather than after it.
        assert_eq!(tui.cursor, "search ".len());
    }

    #[test]
    fn a_placeholder_is_not_cycled_through() {
        // There is only the one, so there is nothing to step to and nothing
        // to count: no cycle, and no indicator in the corner.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert!(tui.cycle.is_none());
        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains("1/1"), "{drawn}");
        assert!(!drawn.contains("2/2"), "{drawn}");
    }

    #[test]
    fn typing_replaces_the_placeholder() {
        // It is the session's text, not the user's: the first key they press
        // puts their character where it was rather than after it.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        type_str(&mut tui, "db");

        assert_eq!((tui.input.as_str(), tui.cursor), ("search db", 9));
        assert_eq!(tui.placeholder, 0);
        assert_eq!(selected(&tui, 40, 16), "");
    }

    #[test]
    fn a_pasted_line_replaces_the_placeholder_as_typing_does() {
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(Event::Paste("db".to_owned()));

        assert_eq!(tui.input, "search db");
    }

    #[test]
    fn enter_runs_the_line_without_the_placeholder() {
        // Enter is the user putting nothing in the placeholder's place, so
        // the line which runs is the one they typed -- `search <TERM?>` is not
        // a search for the word `<TERM?>`.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(press(KeyCode::Enter));

        assert_eq!(tui.previous, "search ");
        assert_eq!(tui.input, "");
        assert_eq!(tui.placeholder, 0);
        // The line ran: a line which had not would have put a caret under it.
        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains('^'), "{drawn}");
    }

    #[test]
    fn a_key_which_types_nothing_still_takes_the_placeholder_away() {
        // The placeholder lasts until the next key, whatever it is: leaving
        // it up while the user moves around the line would leave text in the
        // prompt which is not theirs and is no longer about to be replaced.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(press(KeyCode::Left));

        assert_eq!(tui.input, "search ");
        assert_eq!(tui.placeholder, 0);
    }

    #[test]
    fn no_completions_leave_the_prompt_alone() {
        let mut tui = tui();
        type_str(&mut tui, "xyz");
        tui.complete_with(suggestions(&[]));

        assert_eq!((tui.input.as_str(), tui.cursor), ("xyz", 3));
        assert!(tui.cycle.is_none());

        // The line as it stands and nothing else: a list which holds only
        // what the prompt is already showing has nothing to offer.
        tui.complete_with(suggestions(&["xyz"]));
        assert_eq!((tui.input.as_str(), tui.cursor), ("xyz", 3));
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn a_single_completion_replaces_the_prompt() {
        let mut tui = tui();
        type_str(&mut tui, "he");
        tui.complete_with(suggestions(&["he", "help"]));

        assert_eq!(tui.input, "help");
        // Ready to keep typing where the completion left off.
        assert_eq!(tui.cursor, 4);
        // The cycle stays open on the one completion, so tab goes back to
        // what was typed without esc having to.
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "he");
    }

    #[test]
    fn several_completions_are_cycled_through() {
        let mut tui = tui();
        type_str(&mut tui, "e");
        tui.complete_with(suggestions(&["e", "exit", "export", "echo"]));
        assert_eq!(tui.input, "exit");

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "export");
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "echo");

        // Both directions wrap, and the line as it stands is walked over on
        // the way round rather than skipped: it is one of the things the user
        // may want back.
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "e");
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "exit");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.input, "e");
    }

    #[test]
    fn esc_puts_back_what_was_typed_before_the_cycle() {
        let mut tui = tui();
        type_str(&mut tui, "e");
        tui.complete_with(suggestions(&["e", "exit", "export"]));
        tui.handle_event(press(KeyCode::Down));

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!((tui.input.as_str(), tui.cursor), ("e", 1));
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn any_other_key_takes_the_candidate_and_is_still_handled() {
        let mut tui = tui();
        tui.complete_with(suggestions(&["", "exit", "export"]));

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
        tui.complete_with(suggestions(&["e", "exit", "export"]));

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
        tui.complete_with(suggestions(&["", "exit", "export"]));
        tui.handle_event(Event::Paste(" now".to_owned()));

        assert_eq!(tui.input, "exit now");
        assert!(tui.cycle.is_none());
    }

    #[test]
    fn a_modified_key_does_not_end_a_cycle() {
        // Chords are being kept for commands bound later; ending the cycle on
        // one would make those commands change the prompt as a side effect.
        let mut tui = tui();
        tui.complete_with(suggestions(&["", "exit", "export"]));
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
    fn the_command_input_starts_with_the_focus() {
        // It is what everything else is driven from, so a user who has not
        // asked for another panel is typing a command.
        assert_eq!(tui().focus, Focus::Input);
    }

    #[test]
    fn ctrl_tab_moves_the_focus_clockwise_and_back() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        // Clockwise from the command input along the bottom: up to the main
        // panel on the left, across to the side panel on the right, and back
        // down again.
        for expected in [Focus::Main, Focus::Side, Focus::Input, Focus::Main] {
            tui.handle_event(ctrl_tab(true));
            assert_eq!(tui.focus, expected);
        }

        for expected in [Focus::Input, Focus::Side, Focus::Main] {
            tui.handle_event(ctrl_tab(false));
            assert_eq!(tui.focus, expected);
        }
    }

    #[test]
    fn the_side_panel_takes_the_focus_only_while_it_is_shown() {
        // A hidden panel is one the user cannot see the focus on, so the ring
        // is the two panels which are always there.
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Main);
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        tui.handle_event(ctrl_tab(false));
        assert_eq!(tui.focus, Focus::Side);
    }

    #[test]
    fn closing_the_side_bar_hands_the_focus_back_to_the_command_input() {
        // The panel the focus was on is no longer drawn, and a command can
        // close it just as the key pressed at it can.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");
        tui.handle_event(ctrl_tab(false));
        assert_eq!(tui.focus, Focus::Side);

        session.lock().unwrap().close();
        tui.handle_event(Event::FocusGained);
        assert!(tui.shown.borrow().side_bar.is_none());
        assert_eq!(tui.focus, Focus::Input);
    }

    #[test]
    fn esc_brings_the_focus_back_to_the_command_input() {
        // Whatever the user has got to, typing a command is one key away --
        // with a side bar to close on the way or without one.
        let (mut tui, session) = bound();
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.focus, Focus::Input);
        assert!(tui.shown.borrow().side_bar.is_none());
    }

    #[test]
    fn typing_reaches_the_command_input_only_while_it_has_the_focus() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        for focus in [Focus::Main, Focus::Side] {
            tui.focus = focus;
            type_str(&mut tui, "abc");
            tui.handle_event(press(KeyCode::Enter));
            assert_eq!(tui.input, "", "{focus:?}");
            // Nor did the line which was never typed run.
            assert_eq!(tui.previous, "", "{focus:?}");
        }

        tui.focus = Focus::Input;
        type_str(&mut tui, "abc");
        assert_eq!(tui.input, "abc");
    }

    #[test]
    fn the_main_panel_scrolls_only_while_it_has_the_focus() {
        // The arrows are the command input's own while it has the focus --
        // they step a completion there -- so the panel they move is the one
        // being pointed at.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));

        drawn(&tui, 40, 20);
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::PageDown));
        assert_eq!(main_panel(&tui, 40, 20)[1], "row0");

        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(main_panel(&tui, 40, 20)[1], "row1");
    }

    #[test]
    fn the_side_panel_scrolls_while_it_has_the_focus() {
        // Six words at this width are one to a line, and the panel holds four
        // of them.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo\nthree\nfour\nfive\nsix");
        assert_eq!(side_panel(&tui, 40, 18), ["one", "two", "three", "four"]);

        // The arrows are the command input's own while it has the focus, so
        // the panel only moves once it is the one being pointed at.
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");

        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18), ["two", "three", "four", "five"]);
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");
    }

    #[test]
    fn the_side_panel_stops_at_both_ends_of_its_text() {
        // And keeps no debt at the top: pressing up there must not have to be
        // undone by as many presses of down before anything moves.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo\nthree\nfour\nfive\nsix");
        tui.focus = Focus::Side;
        side_panel(&tui, 40, 18);

        for _ in 0..5 {
            tui.handle_event(press(KeyCode::Up));
        }
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");

        // Four lines fit and there are six, so it stops with the last one at
        // the foot of the panel rather than scrolling into an empty panel.
        for _ in 0..10 {
            tui.handle_event(press(KeyCode::Down));
        }
        assert_eq!(side_panel(&tui, 40, 18), ["three", "four", "five", "six"]);
    }

    #[test]
    fn a_text_which_fits_does_not_scroll_at_all() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo");
        tui.focus = Focus::Side;
        side_panel(&tui, 40, 18);

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18)[..2], ["one", "two"]);
    }

    #[test]
    fn the_next_side_bar_starts_at_the_top_of_its_own_text() {
        // The scroll is where the last side bar left it, which the new one may
        // have no line at -- and is about text the user has finished with.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo\nthree\nfour\nfive\nsix");
        tui.focus = Focus::Side;
        side_panel(&tui, 40, 18);
        for _ in 0..3 {
            tui.handle_event(press(KeyCode::Down));
        }
        assert_eq!(side_panel(&tui, 40, 18)[0], "three");

        session.lock().unwrap().close();
        tui.handle_event(Event::FocusGained);
        show_side_bar(&tui, &session, "other", "alpha\nbeta\ngamma\ndelta");
        assert_eq!(side_panel(&tui, 40, 18)[0], "alpha");
    }

    #[test]
    fn esc_closes_the_side_bar_from_whichever_panel_has_the_focus() {
        // The status bar says `<esc> to hide side bar` without saying where to
        // stand to press it.
        for focus in [Focus::Input, Focus::Main, Focus::Side] {
            let (mut tui, session) = bound();
            show_side_bar(&tui, &session, "help", "text");
            tui.focus = focus;

            tui.handle_event(press(KeyCode::Esc));
            assert!(!session.lock().unwrap().has_sidebar(), "{focus:?}");
            assert_eq!(tui.focus, Focus::Input, "{focus:?}");
        }
    }

    #[test]
    fn the_panel_with_the_focus_is_the_one_marked() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        // The command input and the main panel have no title, so their marks
        // close around nothing; the side panel's close around its own.
        let input = drawn(&tui, 40, 16);
        assert_eq!(input.matches(" >< ").count(), 1, "{input}");
        assert!(input.contains("   help   "), "{input}");

        tui.focus = Focus::Side;
        let side = drawn(&tui, 40, 16);
        assert!(side.contains(" > help < "), "{side}");
        // Both of the untitled panels are unmarked now, and the marks are
        // nowhere twice.
        assert_eq!(side.matches(" >< ").count(), 0, "{side}");

        tui.focus = Focus::Main;
        let main = drawn(&tui, 40, 16);
        assert_eq!(main.matches(" >< ").count(), 1, "{main}");
        assert!(main.contains("   help   "), "{main}");
        // The status bar is not in the ring, so it keeps its plain title
        // whatever has the focus.
        for drawn in [&input, &side, &main] {
            assert!(drawn.contains("Sawmill"), "{drawn}");
            assert!(!drawn.contains("> Sawmill <"), "{drawn}");
        }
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
        // 20 rows rather than 16: the main panel is what is left over, and at
        // 16 it has room for the header and one row.
        let (tui, session) = bound();
        show_table(&tui, &session, &["head"], &[&["one"], &["two"]]);

        let drawn = drawn(&tui, 40, 20);
        assert!(drawn.contains("head"), "{drawn}");
        assert!(drawn.contains("one"), "{drawn}");
        assert!(drawn.contains("two"), "{drawn}");
    }

    #[test]
    fn a_new_tui_shows_the_session_as_it_stands() {
        // The first frame is drawn before any event, so waiting for an
        // `invalidate` to fill the panels would show an empty screen until the
        // user typed something.
        let session = session();
        session
            .lock()
            .unwrap()
            .set_content(table(&["head"], &[&["already here"]]));
        let tui = Tui::new(Arc::clone(&session));

        assert!(drawn(&tui, 40, 16).contains("already here"));
    }

    /// The widths `column_widths` gives a table written out as strings, in the
    /// width the panel has inside its border.
    fn widths(headers: &[&str], rows: &[&[&str]], width: u16) -> Vec<u16> {
        let Data::Table(table) = table(headers, rows) else {
            unreachable!("`table` builds a table")
        };
        column_widths(&table, width).collect()
    }

    #[test]
    fn every_column_asks_for_the_widest_thing_in_it() {
        // Which is a cell in the first column and the header in the second.
        assert_eq!(widths(&["time", "msg"], &[&["00:01", "up"]], 40), [5, 3]);
    }

    #[test]
    fn the_column_with_the_most_room_is_the_one_which_gives_it_up() {
        // 36 columns, less the 2 of the gap, leaves 34 to share. The narrow
        // column is under the cap wherever the cap lands, so it keeps all 4
        // and the wide one takes what is left.
        let wide = "w".repeat(60);
        assert_eq!(widths(&["a", "b"], &[&["1234", &wide]], 36), [4, 30]);
    }

    #[test]
    fn a_panel_with_no_room_still_leaves_every_column_a_column() {
        // The cap stops at one rather than at nothing: a column of no width
        // would be a column the renderer draws nothing in at all.
        let wide = "w".repeat(60);
        assert_eq!(widths(&["a", "b"], &[&["1234", &wide]], 0), [1, 1]);
    }

    #[test]
    fn a_table_with_no_columns_asks_for_no_widths() {
        assert!(widths(&[], &[], 40).is_empty());
    }

    #[test]
    fn a_table_is_drawn_with_its_header_over_its_rows() {
        let (tui, session) = bound();
        show_table(
            &tui,
            &session,
            &["time", "message"],
            &[&["00:01", "started"], &["00:02", "stopped"]],
        );

        // Two columns, each as wide as the widest thing in it, with a gap
        // between them: `time` is five wide, `message` seven.
        assert_eq!(
            main_panel(&tui, 40, 20),
            [
                "time   message",
                "00:01  started",
                "00:02  stopped",
                "",
                "",
                "",
            ]
        );
    }

    #[test]
    fn a_column_is_only_as_wide_as_it_has_to_be() {
        let (tui, session) = bound();
        show_table(&tui, &session, &["a", "b"], &[&["x", "yyyy"]]);

        // The header names the column when the header is the widest thing in
        // it, and a cell does when the cell is.
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["a  b", "x  yyyy"]);
    }

    #[test]
    fn a_table_too_wide_for_the_panel_gives_up_its_widest_columns_first() {
        // 40 columns leaves the panel 36, and the gap takes 2 of those: the
        // narrow column keeps all 4 while the wide one is cut to 30.
        let wide = "w".repeat(60);
        let (tui, session) = bound();
        show_table(&tui, &session, &["a", "b"], &[&["1234", &wide]]);

        let rows = main_panel(&tui, 40, 20);
        assert_eq!(rows[1], format!("1234  {}", "w".repeat(30)));
    }

    #[test]
    fn the_arrows_scroll_the_rows_under_a_header_which_stays_put() {
        // The panel holds a header and five rows at this size.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        assert_eq!(main_panel(&tui, 40, 20)[..3], ["head", "row0", "row1"]);

        press_after_drawing(&mut tui, KeyCode::Down);
        press_after_drawing(&mut tui, KeyCode::Down);
        // The header is not a row, so it does not scroll away with them.
        assert_eq!(main_panel(&tui, 40, 20)[..3], ["head", "row2", "row3"]);

        press_after_drawing(&mut tui, KeyCode::Up);
        assert_eq!(main_panel(&tui, 40, 20)[..3], ["head", "row1", "row2"]);
    }

    #[test]
    fn scrolling_up_stops_at_the_first_row() {
        // And keeps no debt: pressing up at the top must not have to be undone
        // by as many presses of down before anything moves.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        for _ in 0..5 {
            press_after_drawing(&mut tui, KeyCode::Up);
        }
        assert_eq!(main_panel(&tui, 40, 20)[1], "row0");

        press_after_drawing(&mut tui, KeyCode::Down);
        assert_eq!(main_panel(&tui, 40, 20)[1], "row1");
    }

    #[test]
    fn scrolling_down_stops_with_the_last_row_at_the_foot_of_the_panel() {
        // Five rows fit, so the eight-row table stops with rows 3 to 7 shown
        // rather than scrolling on into an empty panel.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(8));
        for _ in 0..20 {
            press_after_drawing(&mut tui, KeyCode::Down);
        }

        let rows = main_panel(&tui, 40, 20);
        assert_eq!(rows, ["head", "row3", "row4", "row5", "row6", "row7"]);
    }

    #[test]
    fn a_table_which_fits_does_not_scroll_at_all() {
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(2));
        press_after_drawing(&mut tui, KeyCode::Down);

        assert_eq!(main_panel(&tui, 40, 20)[..3], ["head", "row0", "row1"]);
    }

    #[test]
    fn a_shorter_table_is_shown_from_a_row_it_has() {
        // The scroll is where the last table left it, which the new one may
        // have no row at; the panel shows its last row rather than nothing.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        for _ in 0..10 {
            press_after_drawing(&mut tui, KeyCode::Down);
        }

        show_content(&tui, &session, numbered(3));
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row2"]);
    }

    #[test]
    fn the_page_keys_move_a_whole_panel_at_a_time() {
        // Five rows fit, so a page down puts the row after the last one on
        // show at the top: nothing is stepped over, and nothing is read twice.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));

        press_after_drawing(&mut tui, KeyCode::PageDown);
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row5"]);

        press_after_drawing(&mut tui, KeyCode::PageDown);
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row10"]);

        press_after_drawing(&mut tui, KeyCode::PageUp);
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row5"]);
    }

    #[test]
    fn the_page_keys_stop_at_the_ends_like_the_arrows_do() {
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(8));
        for _ in 0..5 {
            press_after_drawing(&mut tui, KeyCode::PageDown);
        }
        // Eight rows and room for five: the last page is rows 4 to 8.
        assert_eq!(main_panel(&tui, 40, 20)[1], "row3");

        for _ in 0..5 {
            press_after_drawing(&mut tui, KeyCode::PageUp);
        }
        assert_eq!(main_panel(&tui, 40, 20)[1], "row0");
    }

    #[test]
    fn the_bottom_border_says_which_rows_are_on_show() {
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        assert!(drawn(&tui, 40, 20).contains("1-5 of 20"));

        press_after_drawing(&mut tui, KeyCode::PageDown);
        assert!(drawn(&tui, 40, 20).contains("6-10 of 20"));
    }

    #[test]
    fn the_bar_is_drawn_only_when_there_is_more_than_the_panel_holds() {
        // The thumb is what says where in the table the rows on show are; a
        // table which is all on show has nowhere to say.
        let (tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        assert!(drawn(&tui, 40, 20).contains(THUMB), "no bar for 20 rows");

        show_content(&tui, &session, numbered(3));
        let drawn = drawn(&tui, 40, 20);
        assert!(!drawn.contains(THUMB), "{drawn}");
        // The count is still there: it is what says how many rows there are.
        assert!(drawn.contains("1-3 of 3"), "{drawn}");
    }

    #[test]
    fn an_empty_panel_is_left_unmarked() {
        // Nothing to scroll and nothing to count, for a table with no rows in
        // it and for the panels which are not tables at all.
        let (tui, session) = bound();
        for content in [table(&["head"], &[]), Data::None] {
            show_content(&tui, &session, content);
            let drawn = drawn(&tui, 40, 20);
            assert!(!drawn.contains(THUMB), "{drawn}");
            assert!(!drawn.contains(" of "), "{drawn}");
        }
    }

    #[test]
    fn the_label_counts_the_rows_from_one_and_stops_at_the_last() {
        // The last page is short, so the count has to end at the table rather
        // than a panel's worth past the offset.
        assert_eq!(scroll_label(0, 5, 20).unwrap(), " 1-5 of 20 ");
        assert_eq!(scroll_label(15, 5, 20).unwrap(), " 16-20 of 20 ");
        assert_eq!(scroll_label(18, 5, 20).unwrap(), " 19-20 of 20 ");
        // A table which fits is still counted, so the total is always on show.
        assert_eq!(scroll_label(0, 5, 3).unwrap(), " 1-3 of 3 ");
        // No rows, nothing to say.
        assert_eq!(scroll_label(0, 5, 0), None);
        // A panel with no room for a row still names the row at the offset,
        // rather than counting backwards from it.
        assert_eq!(scroll_label(4, 0, 20).unwrap(), " 5-5 of 20 ");
    }

    #[test]
    fn the_arrows_walk_the_candidates_rather_than_the_rows_while_cycling() {
        // Up and down step the cycle in the command input, which is where the
        // focus is while one is open, so the rows stay where they are.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        tui.complete_with(suggestions(&["", "exit", "export"]));

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.input, "export");
        assert_eq!(main_panel(&tui, 40, 20)[1], "row0");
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
        show_table(&tui, &session, &["head"], &[&["content"]]);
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
        // Counted as rows of the panel rather than as characters: the focus
        // mark on the border is a `>` too.
        assert_eq!(drawn.matches("│ > ").count(), 1, "{drawn}");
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
    fn a_line_of_suggestions_is_drawn_under_the_message_it_belongs_to() {
        // The session marks them with a bullet so that they read as part of
        // what the message says; the panel's own indent is on top of that,
        // which leaves the list two columns in from the caret line above.
        let (tui, session) = bound();
        show_input_message(&tui, &session, "^ - no good\n- expected one of: a, b");

        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("│   ^ - no good"), "{drawn}");
        assert!(drawn.contains("│   - expected one of: a, b"), "{drawn}");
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
        tui.complete_with(suggestions(&["", "exit", "export", "echo"]));

        let first = drawn(&tui, 40, 16);
        assert!(first.contains("> exit"), "{first}");
        // Against the right edge, just inside the panel's padding. Second of
        // four: the line as it stands is the first candidate, and the cycle
        // opens on the one after it.
        assert!(first.contains("1/4 │"), "{first}");

        tui.handle_event(press(KeyCode::Down));
        assert!(drawn(&tui, 40, 16).contains("2/4 │"));

        // Gone once the cycle is over, along with the candidate count it was
        // counting.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!drawn(&tui, 40, 16).contains("2/4"));
    }

    #[test]
    fn the_indicator_is_drawn_on_the_prompt_s_own_row() {
        // It counts the candidate in the prompt, so it has to follow the
        // prompt down the panel rather than stay on the top row.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        tui.complete_with(suggestions(&["", "exit", "export"]));

        let drawn = drawn(&tui, 40, 16);
        let row = drawn
            .lines()
            .find(|line| line.contains("1/3"))
            .expect("the indicator is drawn");
        assert!(row.contains("> exit"), "{drawn}");
    }

    #[test]
    fn cycling_hides_the_cursor() {
        let mut tui = tui();
        tui.complete_with(suggestions(&["", "exit", "export"]));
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
        tui.complete_with(suggestions(&["", "exit", "export"]));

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
