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
//! with it, since typing a command is what the other panels are driven from,
//! and a command which opens the side panel moves the focus there.

use std::cell::{Cell, RefCell};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ratatui::crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyCode, KeyEvent, KeyEventKind,
    KeyModifiers, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
    PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::supports_keyboard_enhancement;
use ratatui::layout::{Constraint, Margin, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Paragraph, Row, Scrollbar, ScrollbarOrientation, ScrollbarState, Table, TableState,
};
use ratatui::{DefaultTerminal, Frame};

use crate::data::display::{self, Data, DataKind};
use crate::session::{
    Key, KeyPress, Scroll, Selection, Session, SidebarOverflow, Status, View, ViewState, ViewWaker,
};

mod prompt;
mod screen;
mod span_tree;
mod wrap;

use prompt::{Action, Prompt};
use screen::{Screen, panel_block, panel_title};
use span_tree::SpanNav;
use wrap::{Fitted, kept, truncate, wrap_lines};

/// The columns left blank between one table column and the next.
const COLUMN_GAP: u16 = 2;

/// Which row of a table the cursor is on, for the panel's bottom border, or
/// `None` when there is no row to name.
///
/// Counted from one: this is read against the rows on the screen, not used to
/// index anything.
fn scroll_label(cursor: usize, total: usize) -> Option<String> {
    (total > 0).then(|| format!(" {} of {total} ", cursor + 1))
}

/// How wide to draw each of a table's columns, in the width the panel has.
/// The rows are any number of tables' under the one row of headings, which is
/// how the spans view lines up the tables of all its spans.
///
/// Every column asks for the widest thing in it, header included. When they do
/// not all fit, no column is cut to less than the widest one which does: the
/// same cap is put on all of them and lowered until the table fits, so the
/// columns which lose room are the ones with most of it.
///
/// A table too wide even then -- more columns than the panel has columns -- is
/// left to the renderer, which cuts it off at the right edge.
fn column_widths<'a>(
    headers: &[String],
    rows: impl IntoIterator<Item = &'a Vec<String>>,
    width: u16,
) -> impl Iterator<Item = u16> {
    let mut natural: Vec<u16> = headers.iter().map(|header| text_width(header)).collect();
    for row in rows {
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

/// The scroll `key` asks for in the main panel: read as a side bar's keys are,
/// so that the same keys move both panels the same way.
fn scroll_of(key: KeyEvent) -> Option<Scroll> {
    key_press(key).and_then(|press| Scroll::from_key(press.key))
}

/// A key press in the terminal's terms, as the session's.
///
/// `None` for a key the session has no name for -- a function key, say: a side
/// bar can only act on the keys it can be told about, so one it could not be
/// told about is not sent at all.
fn key_press(key: KeyEvent) -> Option<KeyPress> {
    let code = match key.code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        _ => return None,
    };

    Some(KeyPress {
        key: code,
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
    })
}

/// The state of the TUI: the crate's one [`View`].
pub struct Tui {
    /// The session being displayed, which every command typed here runs against.
    session: Arc<Mutex<Session>>,
    /// The command input: the line being typed, and everything which types,
    /// edits or completes it; see [`Prompt`].
    prompt: Prompt,
    /// Which panel the keys go to; see [`Focus`].
    focus: Focus,
    /// The first row of the main panel's table which is drawn: what the up and
    /// down keys move.
    scroll: usize,
    /// What of the spans view's tree is open, and which span is selected: what
    /// the arrows move in that view rather than [`Tui::scroll`]. Kept while the
    /// events view is shown, so going back to the spans finds them as they
    /// were left.
    span_nav: SpanNav,
    /// Which of the spans view's tree and a side bar of spans the last key
    /// went to, for the other to follow; see [`Tui::sync_spans`].
    spans_moved: Option<SpansMoved>,
    /// Whether the spans view's tree and a side bar of spans were both shown,
    /// and so in step, after the last event.
    spans_synced: bool,
    /// How many rows of the table the last frame had room for, the header's
    /// row not counted.
    ///
    /// Kept so that scrolling can stop with the last row at the foot of the
    /// panel rather than run on into empty rows. Only drawing knows how tall
    /// the panel is, and a frame is drawn before every key is read, so what it
    /// leaves here is what the next key press works from.
    body_height: Cell<u16>,
    /// The first line of the side panel's text which is drawn: what the side
    /// bar's controller asks to be moved while that panel has the focus.
    ///
    /// `None` until it has been moved, which is the top of the text -- or the
    /// end of it, for a side bar which [tails](SidebarController::tails) its
    /// text, and which is kept at the end as the text grows until it is moved
    /// away from there.
    ///
    /// In a `Cell` because the asking comes back through [`View`], whose
    /// methods take `&self`: the controller is reached with the session
    /// locked, so it cannot be handed a `&mut Tui`.
    scroll_side: Cell<Option<usize>>,
    /// The row of the side panel's text drawn as selected, which the panel is
    /// scrolled to keep in the middle of; `None` while the side bar shown has
    /// nothing selected.
    ///
    /// Pushed here by the session through [`View::set_sidebar_selection`], and
    /// in a `RefCell` for the same reason [`Tui::scroll_side`] is in a `Cell`:
    /// it arrives through `&self`, with the session locked.
    sidebar_selection: RefCell<Option<Selection>>,
    /// How many lines the side panel's text came to once wrapped, and how many
    /// rows the last frame had room for.
    ///
    /// Kept for the same reason as [`Tui::body_height`], and in a pair because
    /// the wrapping is the drawing's too: how many lines there are to scroll
    /// through depends on how wide the panel was when they were wrapped.
    side_extent: Cell<(usize, u16)>,
    /// What the session last said to draw; see [`Shown`].
    shown: RefCell<Shown>,
    /// Set by whatever is rereading the input, or a command printing, to say
    /// the session has moved under us; see [`Woken`].
    woken: Arc<Woken>,
    /// Where in the session's history the user has walked to: the line which
    /// ran that frame, its one-based position, and how many frames there are.
    /// `None` when the history is not being walked, which is the usual state.
    ///
    /// Taken from the session after every event rather than kept here: the
    /// history moves under commands as well as under the arrows -- running a
    /// line ends the walk -- and this is only what to draw.
    history: Option<(String, usize, usize)>,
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
    content: display::Data,
    /// The status bar's text, as the status itself rather than as lines.
    /// Always there, unlike the side bar's: the bar is drawn whether or not it
    /// has anything to say. Kept as the status because only `draw` knows how
    /// wide the bar is, and the input line is fitted to that width; see
    /// [`Tui::status_text`].
    status: Status,
    /// What the side bar's controller has to say for itself, or `None` when
    /// there is no side bar. The side panel is shown exactly when the session
    /// has one.
    side_bar: Option<SideBar>,
    /// What the session has to say about the line last run, drawn in the input
    /// panel under it. Empty when there is nothing to say.
    input_message: String,
}

impl Shown {
    /// How many rows the main panel has to show, which is none unless it is
    /// showing a table.
    fn rows(&self) -> usize {
        match &self.content.kind {
            DataKind::Table(table) => table.rows.len(),
            DataKind::Grouped(groups) => groups.iter().map(|(_, t)| t.rows.len() + 2).sum(),
            _ => 0,
        }
    }

    fn new(state: &ViewState) -> Shown {
        Shown {
            content: state.content.clone(),
            status: state.status.clone(),
            side_bar: state.side_bar.as_deref().map(|side_bar| SideBar {
                title: side_bar.title(),
                text: side_bar.display(),
                overflow: side_bar.overflow(),
                marked: side_bar.marked(),
                bold: side_bar.bold(),
                tails: side_bar.tails(),
            }),
            input_message: state.input_message.clone(),
        }
    }
}

/// A side bar as the view sees it: what it has to draw, and what the
/// controller has said about fitting it into the panel.
#[derive(Debug, Clone, PartialEq)]
struct SideBar {
    /// The panel's border label.
    title: String,
    /// The panel's text.
    text: String,
    /// What to do with a line too wide for the panel.
    overflow: SidebarOverflow,
    /// The lines drawn picked out; see [`SidebarController::marked`].
    marked: Vec<usize>,
    /// The parts of lines drawn in bold; see [`SidebarController::bold`].
    bold: Vec<(usize, Range<usize>)>,
    /// Whether it starts at the end of its text; see
    /// [`SidebarController::tails`].
    tails: bool,
}

/// What the status bar's input line says before the input's own name.
const INPUT_PREFIX: &str = "  <- ";

/// The mark on the end of the status bar's input line for a session which is
/// rereading its input as it changes.
const WATCHING: &str = " (watching for changes)";

/// The same mark for a bar with no room for the long one; see
/// [`Tui::input_line`].
const WATCHING_SHORT: &str = " (watching)";

/// The TUI's [`Waker`]: a flag the event loop looks at between keys.
///
/// A poke and not a message, because two reloads landing before the loop comes
/// round are one thing to do: read the session again and draw it. The loop
/// cannot be interrupted while it waits for a key -- nothing can interrupt a
/// terminal read -- so while there is anything which might wake it, it waits
/// in slices and looks here between them; see [`Tui::event_loop`].
#[derive(Debug, Default)]
struct Woken(AtomicBool);

impl Woken {
    /// Whether the view has been woken since this was last asked, taking the
    /// flag: what has been acted on must not be acted on again.
    fn take(&self) -> bool {
        self.0.swap(false, Ordering::AcqRel)
    }
}

impl ViewWaker for Woken {
    fn wake(&self) {
        self.0.store(true, Ordering::Release);
    }
}

/// How long the event loop waits for a key before looking to see whether it
/// has been woken.
///
/// How long the screen can be out of date for, rather than how often anything
/// is done: a tick with nothing waiting does nothing at all.
const TICK: Duration = Duration::from_millis(100);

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

    /// Which function key to use to shift focus to a panel.
    fn key(self) -> u8 {
        match self {
            Focus::Main => 1,
            Focus::Input => 2,
            Focus::Side => 3,
        }
    }
}

impl Tui {
    pub fn new(session: Arc<Mutex<Session>>) -> Tui {
        // Taken now rather than left empty until the first command: the first
        // frame is drawn before any event arrives, and the session already has
        // the model it was built around.
        let shown = Shown::new(session.lock().expect("session lock poisoned").view_state());

        Tui {
            session,
            prompt: Prompt::default(),
            // The command input: the panel everything else is driven from, and
            // the one a user who has not asked for anything else wants.
            focus: Focus::Input,
            scroll: 0,
            span_nav: SpanNav::default(),
            spans_moved: None,
            spans_synced: false,
            scroll_side: Cell::new(None),
            sidebar_selection: RefCell::new(None),
            side_extent: Cell::new((0, 0)),
            body_height: Cell::new(0),
            shown: RefCell::new(shown),
            woken: Arc::new(Woken::default()),
            history: None,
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
    ///
    /// A reload, or a line a command prints, can land on another thread at
    /// any moment, and a terminal read cannot be interrupted to be told about
    /// it, so the loop waits in slices and looks between them; see [`TICK`]
    /// and [`Woken`]. Any session can be woken, since any can `run` a command.
    fn event_loop(&mut self, mut terminal: DefaultTerminal) -> io::Result<()> {
        while !self.terminated() {
            terminal.draw(|frame| self.draw(frame))?;
            if !self.wait_for_key()? {
                // Woken rather than typed at: round again to draw what the
                // reload left, without a key to handle.
                continue;
            }
            self.handle_event(event::read()?);
        }

        Ok(())
    }

    /// Wait until there is a key to read, or until a reload asks for a redraw.
    ///
    /// `false` says there is nothing to read and the screen is out of date.
    fn wait_for_key(&self) -> io::Result<bool> {
        while !event::poll(TICK)? {
            if self.woken.take() {
                // Read here rather than drawn: everything a reload changed is
                // in the session, and this is the view's own thread -- the one
                // place `invalidate` can be called from.
                self.invalidate(self.session().view_state());
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Handle a key the command input has the focus for, and do whatever it
    /// asks of the session.
    ///
    /// `invalidate` deliberately takes no lock, so handing the session to
    /// itself here cannot deadlock against the guard this holds.
    fn handle_prompt_key(&mut self, key: KeyEvent) {
        match self.prompt.handle_key(key) {
            Some(Action::Submit(line)) => self.session().handle_input(&line, self),
            Some(Action::Complete(line)) => {
                let completion = self.session().complete(&line);
                self.prompt.complete_with(completion);
            }
            // Esc leaves the history before it closes the side bar: the walk
            // is the thing the user is in the middle of, and the side bar is
            // still one more esc away.
            Some(Action::Close) => {
                if self.history.is_some() {
                    self.session().history_reset(self);
                } else {
                    self.session().close();
                }
            }
            // The anchor is the session's part of a walk the prompt does the
            // rest of: where the session's history has been walked to is where
            // the lines already run are read from; see `Prompt::recall_prev`.
            Some(Action::RecallPrev) => {
                let anchor = self.anchor();
                self.prompt.recall_prev(anchor.as_deref());
            }
            Some(Action::RecallNext) => {
                let anchor = self.anchor();
                self.prompt.recall_next(anchor.as_deref());
            }
            None => {}
        }
    }

    /// The line which ran the frame the session's history has been walked to,
    /// or `None` when it is not being walked.
    fn anchor(&self) -> Option<String> {
        self.history.as_ref().map(|(line, _, _)| line.clone())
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

    /// The status bar's three lines: what is being shown, what it is being
    /// read from, and what the session has to say about it.
    ///
    /// Put together here rather than by the session, which has the three
    /// strings but not the width they have to fit into.
    fn status_text(&self, status: &Status, width: u16) -> String {
        format!(
            "{}\n{}\n{}",
            status.summary(),
            self.input_line(status, width),
            message_line(status, width)
        )
    }

    /// The status bar's middle line: what is being read, and, for a session
    /// rereading it as it changes, the mark saying so.
    ///
    /// The mark goes last, so a line drawn as it stands would carry it off the
    /// edge of a narrow bar along with the tail of the input's name. The name
    /// gives way instead: it is cut short and the shorter mark used, since
    /// that the input is live is the one thing on the line the user cannot
    /// work out for themselves.
    fn input_line(&self, status: &Status, width: u16) -> String {
        let line = format!("{INPUT_PREFIX}{}", status.input());
        if !status.watching {
            // Nothing to keep on the screen, so the panel's edge may as well
            // do the cutting, as it does for the other two lines.
            return line;
        }

        let long = format!("{line}{WATCHING}");
        if long.chars().count() <= usize::from(width) {
            return long;
        }

        let short = u16::try_from(WATCHING_SHORT.chars().count()).unwrap_or(u16::MAX);
        // `truncate` leaves a line alone at a width of nothing, there being
        // nothing to be drawn in no columns; here the mark is kept whatever it
        // costs, so a bar that narrow cuts the name away to the `...` saying
        // so.
        let room = width.saturating_sub(short).max(1);
        format!("{}{WATCHING_SHORT}", truncate(&line, room))
    }

    fn draw(&self, frame: &mut Frame) {
        let shown = self.shown.borrow();
        let screen = Screen::new(frame.area(), shown.side_bar.is_some());

        // Unwrapped, unlike the side bar: `status_text` gives exactly the
        // three lines the bar is tall, so wrapping a long one would push the
        // lines below it off the bar altogether. A line too wide for the
        // screen is truncated instead.
        let block = panel_block().title(shown.status.title());
        let text = self.status_text(&shown.status, block.inner(screen.status_bar).width);
        frame.render_widget(Paragraph::new(text).block(block), screen.status_bar);
        self.draw_main(frame, screen.main_panel, &shown.content);
        // The side panel is labelled, since what is in it changes: the label is
        // the controller's own title, so a side bar names itself.
        if let Some((area, side_bar)) = screen.side_panel.zip(shown.side_bar.as_ref()) {
            // Fitted to the panel here rather than by the controller, which
            // never learns how wide the panel it fills is, and rather than by
            // `Paragraph`, whose own wrapping has no hanging indent to offer.
            // The block has already taken its border and padding out of
            // `inner`, so that width is the columns the text really gets.
            let block =
                panel_block().title(panel_title(&side_bar.title, self.focus == Focus::Side));
            let inner = block.inner(area);
            let (text, bold) = match side_bar.overflow {
                SidebarOverflow::Wrap { indent } => {
                    let fitted = wrap_lines(&side_bar.text, inner.width, indent);
                    let bold = wrapped_bold(&fitted, &side_bar.bold);
                    let lines: Vec<String> = fitted.into_iter().map(|f| f.text).collect();
                    (lines.join("\n"), bold)
                }
                SidebarOverflow::Truncate => (
                    truncate(&side_bar.text, inner.width),
                    truncated_bold(&side_bar.text, inner.width, &side_bar.bold),
                ),
            };
            let lines = text.lines().count();
            self.side_extent.set((lines, inner.height));

            // Clamped again here, and not only where the keys move it: the
            // side bar can be replaced by a shorter one while the scroll stays
            // where it was, which would otherwise leave the panel empty.
            let selection = self.sidebar_selection.borrow();
            let offset = match selection.as_ref() {
                Some(selection) => centred(selection.line, inner.height, lines),
                None => self.side_offset(side_bar.tails, lines, inner.height),
            };
            let offset = u16::try_from(offset).unwrap_or(u16::MAX);
            frame.render_widget(
                Paragraph::new(highlighted(
                    &text,
                    selection.as_ref(),
                    &side_bar.marked,
                    &bold,
                ))
                .block(block)
                .scroll((offset, 0)),
                area,
            );
        }

        self.prompt.draw(
            frame,
            screen.input,
            self.focus == Focus::Input,
            &shown.input_message,
            self.history
                .as_ref()
                .map(|(line, n, m)| (line.as_str(), *n, *m)),
        );
    }

    /// Draw whatever the session has rendered into the main panel.
    fn draw_main(&self, frame: &mut Frame, area: Rect, content: &Data) {
        match &content.kind {
            DataKind::Table(table) if !table.rows.is_empty() => self.draw_table(
                frame,
                area,
                &content.headers,
                &table_lines(table).collect::<Vec<_>>(),
            ),
            DataKind::Grouped(groups) if !groups.is_empty() => {
                let lines: Vec<TableLine> = groups
                    .iter()
                    .flat_map(|(description, table)| {
                        std::iter::once(TableLine::Heading(description.join(", ")))
                            .chain(table_lines(table))
                            .chain([TableLine::Blank])
                    })
                    .collect();
                self.draw_table(frame, area, &content.headers, &lines)
            }
            DataKind::Tree(tree) if !tree.is_empty() => {
                self.draw_tree(frame, area, &content.headers, tree)
            }
            // A table with no rows is drawn as an empty panel rather than as
            // its headings over nothing: the headings say which columns are
            // on show, which over no rows reads as a table still loading.
            // `ViewState::set_content` puts the reason in the status bar.
            _ => {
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
    fn draw_table(&self, frame: &mut Frame, area: Rect, headers: &[String], lines: &[TableLine]) {
        let block = self.main_block();
        let inner = block.inner(area);
        // One row of the panel goes to the header, which is drawn in place of
        // the first row rather than above the panel: what is left is the body.
        let visible = inner.height.saturating_sub(1);
        self.body_height.set(visible);

        // Clamped again here, and not only where the keys move it: the content
        // can be replaced by a shorter table while the scroll stays where it
        // was, which would otherwise leave the panel empty.
        //
        // To the last page rather than to the last row, which is where
        // scrolling down stops -- see `scroll_main`. Clamping to the last row
        // leaves a table which now fits showing its last row alone under a
        // panel of blanks, so a filter which leaves eight events reads as one
        // event found.
        let total = lines.len();
        // At least one row of panel, so that a panel with no room for any
        // still shows the row the scroll is at rather than nothing.
        let page = usize::from(visible).max(1);
        let offset = self.scroll.min(total.saturating_sub(page));

        // The table has no selection, so its cursor is the row the arrows move.
        frame.render_widget(labelled(block, offset, total), area);

        if inner.is_empty() {
            return;
        }

        let cells = lines.iter().filter_map(|line| match line {
            TableLine::Row(row, _) => Some(*row),
            _ => None,
        });
        let widths = column_widths(headers, cells, inner.width).map(Constraint::Length);
        let header = Row::new(headers.iter().map(String::as_str)).bold();
        // A heading's row is left empty here and its text drawn over it
        // afterwards, so that it runs across the columns rather than being cut
        // to the first one.
        let rows = lines.iter().map(|line| match line {
            TableLine::Row(row, found) => Row::new(
                row.iter()
                    .enumerate()
                    .map(|(column, cell)| found_cell(cell, column, found)),
            ),
            _ => Row::default().height(1),
        });

        let mut state = TableState::new().with_offset(offset);
        frame.render_stateful_widget(
            Table::new(rows, widths)
                .header(header)
                .column_spacing(COLUMN_GAP),
            inner,
            &mut state,
        );
        for (y, line) in (inner.y + 1..inner.bottom()).zip(&lines[offset..]) {
            if let TableLine::Heading(heading) = line {
                let row = Rect::new(inner.x, y, inner.width, 1);
                frame.render_widget(Span::raw(heading.as_str()).bold(), row);
            }
        }
        draw_scrollbar(frame, area, offset, visible, total);
    }

    /// Draw the spans view: the spans on show as a tree down a column of
    /// their own on the left, headed as the `span` column, each in a row of what it has for the
    /// other columns, under headings held at the top as a table's are.
    ///
    /// The columns are sized to every row in the tree, the events' included,
    /// rather than to the rows on show, so that they hold still as the tree is
    /// walked.
    fn draw_tree(&self, frame: &mut Frame, area: Rect, headers: &[String], tree: &display::Tree) {
        let block = self.main_block();
        let inner = block.inner(area);
        let visible = inner.height.saturating_sub(1);
        self.body_height.set(visible);

        let lines = self.span_nav.lines(tree);
        let total = lines.len();
        let selected = self.span_nav.selected(&lines);
        let offset = centred(selected, visible, total);
        let at = lines.get(selected).map_or(0, |l| l.ordinal);
        let label = labelled(block, at, self.span_nav.total(tree));
        frame.render_widget(label, area);

        if inner.is_empty() {
            return;
        }

        let tree_width = lines
            .iter()
            .map(|l| text_width(&l.cell))
            .chain([text_width(&tree.heading)])
            .max()
            .unwrap_or(0);
        let rest = inner
            .width
            .saturating_sub(tree_width.saturating_add(COLUMN_GAP));
        let widths = std::iter::once(tree_width)
            .chain(column_widths(headers, tree.rows(), rest))
            .map(Constraint::Length);
        let header = Row::new(
            std::iter::once(tree.heading.as_str()).chain(headers.iter().map(String::as_str)),
        )
        .bold();
        // A line's cells are counted from the first column after the tree's,
        // as its table's search marks are.
        let rows = lines.iter().map(|line| {
            let found = line.found();
            let cell = match line.marked.is_empty() {
                true => Text::raw(line.cell.as_str()),
                false => styled_line(&line.cell, None, &line.marked).into(),
            };
            Row::new(
                std::iter::once(cell).chain(
                    line.row()
                        .iter()
                        .enumerate()
                        .map(|(column, cell)| found_cell(cell, column, found)),
                ),
            )
        });

        let mut state = TableState::new()
            .with_offset(offset)
            .with_selected(Some(selected));
        frame.render_stateful_widget(
            Table::new(rows, widths)
                .header(header)
                .column_spacing(COLUMN_GAP)
                .row_highlight_style(Style::new().reversed()),
            inner,
            &mut state,
        );
        draw_scrollbar(frame, area, offset, visible, total);
    }

    /// Hand a key to the spans view's tree: up and down move through it;
    /// right steps the span on through collapsed, its spans
    /// and its events, and left steps it back, with shift the spans inside
    /// it as well -- and they move the window, past the deepest level or back
    /// up from the top. Tab is right for every span on show with the same
    /// name, and shift-tab is shift-right for them.
    fn tree_key(&mut self, key: KeyEvent, tree: &display::Tree) {
        let all = key.modifiers.contains(KeyModifiers::SHIFT);
        self.spans_moved = Some(SpansMoved::Tree);
        let page = self.body_height.get();
        let mut shift = None;
        match key.code {
            KeyCode::Left => shift = self.span_nav.collapse(tree, all),
            KeyCode::Right => shift = self.span_nav.expand(tree, all, false),
            KeyCode::Tab => shift = self.span_nav.expand(tree, false, true),
            KeyCode::BackTab => shift = self.span_nav.expand(tree, true, true),
            _ => {
                if let Some(by) = scroll_of(key) {
                    self.span_nav.step(tree, by, page)
                }
            }
        }
        // Run as a line, as a side bar's pick is: the window is the filter's,
        // and moving it is a frame in the history like any other filter.
        if let Some(shift) = shift {
            let mut session = self.session();
            let line = shift.line(tree, session.state.filter.clone());
            session.handle_input(&line, self);
        }
    }

    /// The spans view's tree, when that is what the main panel shows.
    fn shown_tree(&self) -> Option<Arc<display::Tree>> {
        match &self.shown.borrow().content.kind {
            DataKind::Tree(tree) => Some(Arc::clone(tree)),
            _ => None,
        }
    }

    /// Move the main panel up or down, as far as the table allows.
    fn scroll_main(&mut self, by: Scroll) {
        let rows = self.shown.borrow().rows();
        self.scroll = scrolled(self.scroll, by, self.body_height.get(), rows);
    }

    /// Move the side panel by one step of whatever the side bar's controller
    /// has asked for, as far as its text allows.
    ///
    /// The controller says which way and how far in its own terms; how far
    /// that is in lines, and whether there are any to move through, is known
    /// only here -- the text is wrapped and the panel measured while drawing.
    fn scroll_side(&self, by: Scroll) {
        let (lines, height) = self.side_extent.get();
        let tails = self
            .shown
            .borrow()
            .side_bar
            .as_ref()
            .is_some_and(|s| s.tails);
        let offset = scrolled(self.side_offset(tails, lines, height), by, height, lines);
        // Moved back to the end is moved back to following it.
        let end = lines.saturating_sub(usize::from(height));
        self.scroll_side
            .set((!tails || offset < end).then_some(offset));
    }

    /// The first line of the side panel's text to draw, of `lines` in a panel
    /// `height` rows tall, when nothing is selected.
    ///
    /// Clamped here rather than only where the keys move it: the side bar's
    /// text can shrink under it -- a command's output is emptied as it is run
    /// again -- which would otherwise leave the panel empty.
    fn side_offset(&self, tails: bool, lines: usize, height: u16) -> usize {
        match self.scroll_side.get() {
            Some(offset) => offset.min(lines.saturating_sub(1)),
            None if tails => lines.saturating_sub(usize::from(height)),
            None => 0,
        }
    }

    fn handle_event(&mut self, event: Event) {
        match event {
            // Terminals which report key repeats and releases would otherwise
            // type each key more than once.
            // Asked for every key, a terminal sends shift and the locks on
            // their own too: those are held for another key, not pressed, so
            // must not end a cycle or move a tree the way a key does.
            Event::Key(KeyEvent {
                code:
                    KeyCode::Modifier(_) | KeyCode::CapsLock | KeyCode::NumLock | KeyCode::ScrollLock,
                ..
            }) => {}
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Paste(text) => self.prompt.take_paste(&text),
            _ => {}
        }

        // Commands hand the view its new state through `invalidate`, but the
        // keys handled here change the session without running one -- ctrl-c
        // ends it, esc closes the side bar -- so the state is taken again
        // after every event, through the same one place which reads it.
        let mut session = self.session();
        self.invalidate(session.view_state());
        // And where the history has been walked to, which is the session's as
        // well but is not part of what it hands the view to draw.
        let history = session.history_indicator();
        // Asked once per event, since it is the opening which moves the focus:
        // asking takes the flag, so a side bar left open does not take the
        // focus back from every key after it.
        let opened_sidebar = session.take_sidebar_opened();
        let new_sidebar = session.take_sidebar_new();
        let main_focused = session.take_main_focused();
        drop(session);
        self.history = history;

        // The next side bar is a fresh piece of text, and starts at the top of
        // it -- or the end -- rather than wherever the last one was left,
        // whether that one was closed first or shown over.
        if new_sidebar {
            self.scroll_side.set(None);
        }

        // A panel which has gone cannot keep the focus: the side bar can be
        // closed by the very key aimed at it, and by a command as well. Read
        // after the state is taken, since that is what says the panel has gone.
        if self.shown.borrow().side_bar.is_none() {
            if self.focus == Focus::Side {
                self.focus = Focus::Input;
            }
            self.scroll_side.set(None);
        } else if opened_sidebar {
            // A side bar which has just opened is what the user asked for, so
            // the keys go to it -- the arrows read it rather than the table
            // under it, and esc hands them back to the command input.
            self.focus = Focus::Side;
        }
        if main_focused {
            self.focus = Focus::Main;
        }

        self.sync_spans(new_sidebar);
    }

    /// Keep the spans view's tree and a side bar of spans in step while both
    /// are shown: what one collapses, the other does, and the selection moves
    /// in both.
    ///
    /// The one a key went to leads. With no key to either -- a line was run
    /// -- a side bar which has just opened takes the tree's, and otherwise
    /// the tree follows the side bar, which is the one of the two listing
    /// every span.
    fn sync_spans(&mut self, new_sidebar: bool) {
        let moved = self.spans_moved.take();
        let Some(tree) = self.shown_tree() else {
            self.spans_synced = false;
            return;
        };
        let session = self.session.lock().expect("session lock poisoned");
        let Some(fold) = session.sidebar_span_fold() else {
            self.spans_synced = false;
            return;
        };
        drop(session);
        let joined = !self.spans_synced;
        self.spans_synced = true;
        match moved {
            Some(SpansMoved::Tree) => {}
            Some(SpansMoved::Side) => return self.span_nav.follow(&tree, &fold),
            None if joined && new_sidebar => {}
            None => return self.span_nav.follow(&tree, &fold),
        }
        let fold = self.span_nav.fold(&tree);
        let mut session = self.session.lock().expect("session lock poisoned");
        session.set_sidebar_span_fold(&fold, self);
        // The side bar's text has changed under what was taken to draw.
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

        // The ring is the panels on the screen, so a key for the side panel
        // while it is closed falls through to the focused panel, which has
        // nothing bound to it.
        if let KeyCode::F(n) = key.code
            && key.modifiers.is_empty()
            && let Some(focus) = Focus::ring(self.shown.borrow().side_bar.is_some())
                .iter()
                .find(|f| f.key() == n)
        {
            self.focus = *focus;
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

        // Shift and the arrows walk the session's history, which the arrows
        // alone used to do: those are the lines already run now, which is what
        // a terminal's arrows do and what the user reaches for far more often.
        // Only from the command input, which is the panel a walk is driven and
        // drawn from -- and only shift on its own, so that a chord with ctrl or
        // alt in it as well is still free for a command bound later.
        if key.modifiers == KeyModifiers::SHIFT && self.focus == Focus::Input {
            match key.code {
                KeyCode::Up => return self.session().history_prev(self),
                KeyCode::Down => return self.session().history_next(self),
                _ => {}
            }
        }

        // A bare q closes the side bar as esc does, as it would a pager -- but
        // only while the bar has the focus, since at the prompt it is a letter
        // of a command.
        let key = if self.focus == Focus::Side
            && key.code == KeyCode::Char('q')
            && key.modifiers.is_empty()
        {
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)
        } else {
            key
        };

        // Everything else goes to the side bar's controller while its panel has
        // the focus -- modifiers and all, since what a side bar does with a key
        // is its own business. Esc is the exception: it closes the bar, which
        // is what the status bar tells the user it does, so the controller
        // never sees it and cannot keep the user in there.
        if self.focus == Focus::Side && key.code != KeyCode::Esc {
            if let Some(press) = key_press(key) {
                self.spans_moved = Some(SpansMoved::Side);
                self.session().press(press, self);
            }
            return;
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
            Focus::Input => self.handle_prompt_key(key),
            Focus::Main => {
                if let Some(tree) = self.shown_tree() {
                    self.tree_key(key, &tree)
                } else if let Some(by) = scroll_of(key) {
                    self.scroll_main(by)
                }
            }
            // The side panel's keys are its controller's, and are handled
            // above: nothing is left to do with one here.
            Focus::Side => {}
        }
    }
}

/// The two trees of spans a key can move; see [`Tui::sync_spans`].
#[derive(Debug, Clone, Copy, PartialEq)]
enum SpansMoved {
    /// The spans view's, in the main panel.
    Tree,
    /// A side bar of spans.
    Side,
}

/// The status bar's last line: the message, cut short to fit and followed by
/// where to read the rest of it if it is one which says so, and otherwise left
/// for the panel's edge to clip; see [`Status::message_continued`].
fn message_line(status: &Status, width: u16) -> String {
    let line = status.message();
    let Some(continued) = status.message_continued() else {
        return line;
    };
    if line.chars().count() <= usize::from(width) {
        return line;
    }
    let room = usize::from(width).saturating_sub(continued.chars().count());
    // As in `input_line`: at least a column, since `truncate` leaves a line
    // alone at a width of nothing, and the pointer is kept whatever it costs.
    let room = u16::try_from(room).unwrap_or(u16::MAX).max(1);
    format!("{}{continued}", truncate(&line, room))
}

/// A line of the main panel's table: a row of cells with where the search
/// term was found in them, or a grouped table's heading over a group, or the
/// blank line after one.
enum TableLine<'a> {
    Row(&'a Vec<String>, &'a [(usize, Range<usize>)]),
    Heading(String),
    Blank,
}

fn table_lines(table: &display::Table) -> impl Iterator<Item = TableLine<'_>> {
    table
        .rows
        .iter()
        .enumerate()
        .map(|(i, row)| TableLine::Row(row, table.found.get(i).map_or(&[][..], Vec::as_slice)))
}

/// The main panel's block with the cursor's row along its bottom: the
/// scrollbar beside the rows says how far down they are, and this says which
/// row the cursor is on and how many there are in all.
fn labelled(block: Block<'static>, cursor: usize, total: usize) -> Block<'static> {
    match scroll_label(cursor, total) {
        Some(label) => block.title_bottom(Line::from(label).right_aligned()),
        None => block,
    }
}

/// The main panel's scrollbar, drawn into its right border and inset a row at
/// each end so that the corners and the label along the bottom are left
/// alone.
///
/// Only when there is something to scroll: a bar which fills its whole track
/// says nothing, and would draw a track down a panel which is showing
/// everything it has.
fn draw_scrollbar(frame: &mut Frame, area: Rect, offset: usize, visible: u16, total: usize) {
    if total <= usize::from(visible) {
        return;
    }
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

/// Where a panel's first row is after one step of `by`, from `offset`.
///
/// `height` is how many rows the last frame had room for, which is what a page
/// is; a panel too short for even one row still moves by one, or the keys
/// would do nothing at all. Down stops with the last of the `total` rows at the
/// foot of the panel: scrolling on into rows which are not there would only
/// empty it.
fn scrolled(offset: usize, by: Scroll, height: u16, total: usize) -> usize {
    let page = usize::from(height).max(1);
    match by {
        Scroll::Up => offset.saturating_sub(1),
        Scroll::PageUp => offset.saturating_sub(page),
        Scroll::Down => offset.saturating_add(1).min(total.saturating_sub(page)),
        Scroll::PageDown => offset.saturating_add(page).min(total.saturating_sub(page)),
        Scroll::Home => 0,
        Scroll::End => total.saturating_sub(page),
    }
}

/// The first of `total` rows to draw in a panel `height` rows tall, to keep
/// row `selected` in the middle of it.
///
/// The panel is kept full: at either end it stops rather than scrolling on
/// into empty rows, which is why the middle is only where the selection sits
/// while there are rows on both sides of it.
fn centred(selected: usize, height: u16, total: usize) -> usize {
    let height = usize::from(height);
    selected
        .saturating_sub(height / 2)
        .min(total.saturating_sub(height))
}

/// The side panel's text as lines, with the selected row's columns picked out,
/// the marked rows in bold, and the parts of rows in `bold` too.
///
/// The columns are counted in characters of the line as the side bar wrote it,
/// which is what a line cut short by [`truncate`] keeps the start of -- a side
/// bar which has a selection marks the front of its lines, where nothing is
/// ever cut from.
fn highlighted(
    text: &str,
    selection: Option<&Selection>,
    marked: &[usize],
    bold: &[(usize, Range<usize>)],
) -> Vec<Line<'static>> {
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let selected = selection.filter(|s| s.line == i);
            let bold: Vec<Range<usize>> = bold
                .iter()
                .filter(|(at, _)| *at == i)
                .map(|(_, range)| range.clone())
                .collect();
            let line = match (selected, bold.is_empty()) {
                (None, true) => Line::raw(line.to_owned()),
                (selected, _) => styled_line(line, selected.map(|s| &s.columns), &bold),
            };
            match marked.contains(&i) {
                true => line.bold(),
                false => line,
            }
        })
        .collect()
}

/// A cell of the main panel's table, with the search term in bold wherever
/// `found` says it is in this column.
///
/// Cut at its first line break, as a row a line tall would draw it anyway:
/// a break left in the middle of a line of spans is not a break at all, and
/// the text after it would be drawn on the end of the first line.
fn found_cell<'a>(cell: &'a str, column: usize, found: &[(usize, Range<usize>)]) -> Text<'a> {
    let bold: Vec<Range<usize>> = found
        .iter()
        .filter(|(at, _)| *at == column)
        .map(|(_, range)| range.clone())
        .collect();
    match bold.is_empty() {
        true => Text::raw(cell),
        false => styled_line(cell.lines().next().unwrap_or(""), None, &bold).into(),
    }
}

/// One line with the columns in `reversed` reversed and the ones in `bold`
/// bold, each run of characters styled alike its own span.
fn styled_line(
    line: &str,
    reversed: Option<&Range<usize>>,
    bold: &[Range<usize>],
) -> Line<'static> {
    let chars: Vec<char> = line.chars().collect();
    let mut cuts = vec![0, chars.len()];
    cuts.extend(
        reversed
            .into_iter()
            .chain(bold)
            .flat_map(|range| [range.start, range.end])
            .map(|at| at.min(chars.len())),
    );
    cuts.sort_unstable();
    cuts.dedup();
    let spans = cuts.windows(2).map(|run| {
        let span = Span::raw(chars[run[0]..run[1]].iter().collect::<String>());
        let span = match reversed.is_some_and(|r| r.contains(&run[0])) {
            true => span.reversed(),
            false => span,
        };
        match bold.iter().any(|r| r.contains(&run[0])) {
            true => span.bold(),
            false => span,
        }
    });
    Line::from(spans.collect::<Vec<_>>())
}

/// The bold parts of the lines a side bar wrote, moved onto the lines they
/// were wrapped into -- a part broken across two of them is bold on both.
fn wrapped_bold(fitted: &[Fitted], bold: &[(usize, Range<usize>)]) -> Vec<(usize, Range<usize>)> {
    let mut moved = Vec::new();
    for (row, fitted) in fitted.iter().enumerate() {
        let end = fitted.start + fitted.text.chars().count().saturating_sub(fitted.indent);
        for (_, range) in bold.iter().filter(|(line, _)| *line == fitted.line) {
            let (from, to) = (range.start.max(fitted.start), range.end.min(end));
            if from < to {
                let shift = |at: usize| at - fitted.start + fitted.indent;
                moved.push((row, shift(from)..shift(to)));
            }
        }
    }
    moved
}

/// The bold parts of the lines a side bar wrote, as far as [`truncate`] keeps
/// them at `width`: the dots in place of what it cut are never bold.
fn truncated_bold(
    text: &str,
    width: u16,
    bold: &[(usize, Range<usize>)],
) -> Vec<(usize, Range<usize>)> {
    let lines: Vec<&str> = text.split('\n').collect();
    bold.iter()
        .filter_map(|(line, range)| {
            let end = range.end.min(kept(lines.get(*line)?, width));
            (range.start < end).then_some((*line, range.start..end))
        })
        .collect()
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

    fn waker(&self) -> Option<Arc<dyn ViewWaker>> {
        Some(Arc::clone(&self.woken) as Arc<dyn ViewWaker>)
    }

    fn scroll_sidebar(&self, by: Scroll) {
        self.scroll_side(by);
    }

    fn sidebar_height(&self) -> usize {
        usize::from(self.side_extent.get().1)
    }

    fn set_sidebar_selection(&self, selection: Option<Selection>) {
        *self.sidebar_selection.borrow_mut() = selection;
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
        //
        // Every key is asked for as an escape code, since a key which types
        // text is otherwise sent as its text and shift is lost from it -- and
        // shift and space is what steps the spans inside a span along with it.
        // The alternate keys come with them, so that shift and a letter still
        // types the capital rather than the letter with shift held.
        let enhanced = supports_keyboard_enhancement().unwrap_or(false);
        if enhanced
            && let Err(e) = execute!(
                io::stdout(),
                PushKeyboardEnhancementFlags(
                    KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALL_KEYS_AS_ESCAPE_CODES
                        | KeyboardEnhancementFlags::REPORT_ALTERNATE_KEYS
                )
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

    use std::path::PathBuf;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::ModifierKeyCode;
    use ratatui::layout::Position;
    use ratatui::style::Modifier;

    use super::*;
    use crate::data::model::Model;
    use crate::session::{History, SidebarController, State};
    use crate::{input::InputSource, session::Completion};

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

    /// The keys which walk the session's history: the arrows alone are the
    /// prompt's own now.
    fn shift_arrow(up: bool) -> Event {
        let code = if up { KeyCode::Up } else { KeyCode::Down };
        Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT))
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
            InputSource::None,
            Model::new(),
            None,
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
    ///
    /// It scrolls on the same keys the real ones do -- the panel's scrolling
    /// is the view's, but it only happens because a controller asks for it --
    /// and keeps every press it is given, so that a test can see which keys
    /// reached it.
    struct FakeSidebar {
        title: &'static str,
        text: &'static str,
        /// Whether it is a list rather than a page: cut short at the panel's
        /// edge, with a selected row which the panel keeps in the middle, as
        /// the history side bar is. `Some` gives the line the selection is on.
        listing: Option<usize>,
        keys: Arc<Mutex<Vec<KeyPress>>>,
    }

    impl FakeSidebar {
        fn new(title: &'static str, text: &'static str) -> FakeSidebar {
            FakeSidebar {
                title,
                text,
                listing: None,
                keys: Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// The same side bar, fitted into the panel the way a list is, with
        /// the selection on `line`.
        fn listing(title: &'static str, text: &'static str, line: usize) -> FakeSidebar {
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

        fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
            self.keys.lock().unwrap().push(key);
            let by = match key.key {
                Key::Up => Scroll::Up,
                Key::Down => Scroll::Down,
                Key::PageUp => Scroll::PageUp,
                Key::PageDown => Scroll::PageDown,
                _ => return,
            };
            view.scroll_sidebar(by);
        }
    }

    /// A side bar which tails its text, as the output of a command does, with
    /// the text shared so that a test can add to it while it is shown.
    struct TailSidebar(Arc<Mutex<String>>);

    impl SidebarController for TailSidebar {
        fn command(&self) -> &'static str {
            "tail"
        }

        fn title(&self) -> String {
            "tail".to_owned()
        }

        fn display(&self) -> String {
            self.0.lock().unwrap().clone()
        }

        fn tails(&self) -> bool {
            true
        }

        fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
            let by = match key.key {
                Key::Up => Scroll::Up,
                Key::Down => Scroll::Down,
                _ => return,
            };
            view.scroll_sidebar(by);
        }
    }

    /// Show a [`TailSidebar`] of `lines` numbered lines, with the side panel
    /// given the focus: what it holds, to be added to.
    fn show_tail_side_bar(
        tui: &mut Tui,
        session: &Arc<Mutex<Session>>,
        lines: usize,
    ) -> Arc<Mutex<String>> {
        let text = Arc::new(Mutex::new(String::new()));
        for _ in 0..lines {
            add_line(&text);
        }
        let mut locked = session.lock().unwrap();
        locked.show_sidebar(Box::new(TailSidebar(Arc::clone(&text))), tui);
        taken_as_new(tui, &mut locked);
        drop(locked);
        tui.focus = Focus::Side;
        text
    }

    /// Put another numbered line on the end of a [`TailSidebar`]'s text.
    fn add_line(text: &Mutex<String>) {
        let mut text = text.lock().unwrap();
        let n = text.lines().count() + 1;
        if n > 1 {
            text.push('\n');
        }
        text.push_str(&format!("line{n}"));
    }

    /// Draw the side panel of what `session` now shows, as a wake would.
    fn side_panel_now(tui: &Tui, session: &Arc<Mutex<Session>>) -> Vec<String> {
        tui.invalidate(session.lock().unwrap().view_state());
        side_panel(tui, 40, 18)
    }

    /// A side bar which does nothing with the keys it is given, to show that
    /// the panel moves only because a controller asks it to.
    struct DeafSidebar;

    impl SidebarController for DeafSidebar {
        fn command(&self) -> &'static str {
            "deaf"
        }

        fn title(&self) -> String {
            "deaf".to_owned()
        }

        fn display(&self) -> String {
            "one\ntwo\nthree\nfour\nfive\nsix".to_owned()
        }

        fn on_press(&mut self, _key: KeyPress, _session: &mut Session, _view: &dyn View) {}
    }

    /// A table to draw, from headers and rows written out as strings.
    fn table(headers: &[&str], rows: &[&[&str]]) -> Data {
        Data {
            headers: headers.iter().map(|h| (*h).to_owned()).collect(),
            kind: DataKind::Table(Arc::new(display::Table {
                rows: rows
                    .iter()
                    .map(|row| row.iter().map(|c| (*c).to_owned()).collect())
                    .collect(),
                found: Vec::new(),
            })),
        }
    }

    /// A table of `count` rows, numbered so that a test can tell which of them
    /// the panel is showing.
    fn numbered(count: usize) -> Data {
        let rows: Vec<Vec<String>> = (0..count).map(|i| vec![format!("row{i}")]).collect();
        Data {
            headers: vec!["head".to_owned()],
            kind: DataKind::Table(Arc::new(display::Table {
                rows,
                found: Vec::new(),
            })),
        }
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

    /// The rows of the command input, top to bottom, with the borders and the
    /// padding taken off.
    ///
    /// Not trimmed at the right, unlike the other panels': the history's
    /// indicator is drawn against that edge, so where it sits is part of what
    /// a test is looking at.
    fn input_panel(tui: &Tui, width: u16, height: u16) -> Vec<String> {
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
    fn show_side_bar(
        tui: &Tui,
        session: &Arc<Mutex<Session>>,
        title: &'static str,
        text: &'static str,
    ) -> Arc<Mutex<Vec<KeyPress>>> {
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
    fn taken_as_new(tui: &Tui, session: &mut Session) {
        tui.invalidate(session.view_state());
        if session.take_sidebar_new() {
            tui.scroll_side.set(None);
        }
    }

    /// Show a side bar whose text is a list, as the history's is, with its
    /// selection on `line`.
    fn show_list_side_bar(
        tui: &Tui,
        session: &Arc<Mutex<Session>>,
        text: &'static str,
        line: usize,
    ) {
        let mut session = session.lock().unwrap();
        session.show_sidebar(Box::new(FakeSidebar::listing("list", text, line)), tui);
        taken_as_new(tui, &mut session);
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

    /// Type each line and press enter, as a user filling the history does.
    ///
    /// At the prompt, which a user gets back to before typing: a line can
    /// move the focus away from it -- `view` to the main panel.
    fn run_lines(tui: &mut Tui, lines: &[&str]) {
        for line in lines {
            tui.focus = Focus::Input;
            type_str(tui, line);
            tui.handle_event(press(KeyCode::Enter));
        }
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
    fn keys_with_nothing_bound_to_them_are_ignored() {
        // `up` is bound only while cycling, and `home` not at all.
        let tui = typed(&[
            KeyCode::Char('a'),
            KeyCode::Up,
            KeyCode::F(12),
            KeyCode::Home,
        ]);
        assert_eq!(tui.prompt.input, "a");
        assert!(!tui.terminated());
        assert!(tui.shown.borrow().side_bar.is_none());
    }

    #[test]
    fn enter_submits_the_line_to_the_session() {
        let (mut tui, session) = bound();
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Enter));

        // Cleared before the session sees the line, so a redraw from inside
        // `handle_input` shows the next prompt rather than the line running.
        assert_eq!(tui.prompt.input, "");
        assert_eq!(tui.prompt.cursor, 0);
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

        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("", 0));
        assert!(tui.prompt.cycle.is_none());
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
        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("help ", 5));
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> help"), "{drawn}");
        assert!(drawn.contains("1/2"), "{drawn}");
    }

    #[test]
    fn tab_shows_the_first_of_several_completions_in_the_prompt() {
        // `hi` names both `history` and `highlight`. The candidate on show is
        // what says which one the indicator in the corner is counting, so the
        // prompt has to change as the cycle starts -- a count over the line
        // the user typed says nothing at all.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!(
            (tui.prompt.input.as_str(), tui.prompt.cursor),
            ("highlight ", 10)
        );
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> highlight"), "{drawn}");
        // Second of three: the line as it stands is the first.
        assert!(drawn.contains("1/3"), "{drawn}");
    }

    #[test]
    fn a_placeholder_stands_in_the_prompt_as_selected_text() {
        // End to end: `search` takes free text, which there is nothing to
        // offer a list of, so what the session sends is a placeholder saying
        // what belongs there.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!(tui.prompt.input, "search <TERM?>");
        // Selected, every character of it: the cursor is hidden while it is
        // shown, rather than sitting on its first character and inverting
        // that one back.
        assert_eq!(selected(&tui, 40, 16), "<TERM?>");
        assert_eq!(cursor(&tui, 40, 16), None);
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> search <TERM?>"), "{drawn}");
        // The prompt still knows where what is typed will go, which is in
        // front of the selection rather than after it.
        assert_eq!(tui.prompt.cursor, "search ".len());
    }

    #[test]
    fn a_placeholder_is_not_cycled_through() {
        // There is only the one, so there is nothing to step to and nothing
        // to count: no cycle, and no indicator in the corner.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert!(tui.prompt.cycle.is_none());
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

        assert_eq!(
            (tui.prompt.input.as_str(), tui.prompt.cursor),
            ("search db", 9)
        );
        assert_eq!(tui.prompt.placeholder, 0);
        assert_eq!(selected(&tui, 40, 16), "");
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

        assert_eq!(tui.prompt.previous, "search ");
        assert_eq!(tui.prompt.input, "");
        assert_eq!(tui.prompt.placeholder, 0);
        // The line ran: a line which had not would have put a caret under it.
        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains('^'), "{drawn}");
    }

    #[test]
    fn esc_closes_the_side_bar() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "the help text");
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Esc));

        assert!(!session.lock().unwrap().has_sidebar());
        // Closing is all esc does: the line being typed is not the side bar,
        // and is still there to finish.
        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("help", 4));
    }

    #[test]
    fn esc_does_not_close_the_side_bar_while_cycling() {
        // Cycling has its own use for esc -- putting back the text a candidate
        // replaced -- and that use comes first, so the side bar stays open.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "the help text");
        type_str(&mut tui, "e");
        tui.prompt
            .complete_with(suggestions(&["e", "exit", "export"]));

        tui.handle_event(press(KeyCode::Esc));

        assert_eq!(tui.prompt.input, "e");
        assert!(session.lock().unwrap().has_sidebar());

        // The cycle is over, so the next esc closes as usual.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }

    #[test]
    fn a_modified_key_does_not_end_a_cycle() {
        // Chords are being kept for commands bound later; ending the cycle on
        // one would make those commands change the prompt as a side effect.
        let mut tui = tui();
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::ALT,
        )));

        assert_eq!(tui.prompt.input, "exit");
        assert!(tui.prompt.cycle.is_some());
    }

    #[test]
    fn a_modifier_pressed_on_its_own_does_not_end_a_cycle() {
        // Every key is asked for as an escape code, so shift arrives alone
        // as the user reaches for the key it is held for.
        let mut tui = tui();
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.prompt.input, "exit");
        assert!(tui.prompt.cycle.is_some());
    }

    #[test]
    fn ctrl_c_quits() {
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_c());

        assert!(tui.terminated());
        // Through the session rather than by a flag of the tui's own, so that
        // a session held elsewhere sees the same end the user asked for.
        assert!(session.lock().unwrap().terminated());
        // The `c` is not also typed into the command input.
        assert_eq!(tui.prompt.input, "");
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
        tui.handle_event(press(KeyCode::F(12)));
        tui.handle_event(Event::Resize(10, 10));

        assert!(!tui.terminated());
    }

    #[test]
    fn other_modified_keys_are_left_free_for_later() {
        let mut tui = tui();
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('a'), modifiers)));
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, modifiers)));
        }

        assert_eq!(tui.prompt.input, "");
        assert!(!tui.terminated());
    }

    #[test]
    fn shifted_characters_are_typed() {
        let mut tui = tui();
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.prompt.input, "A");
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

        assert_eq!(tui.prompt.input, "");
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
    fn the_function_keys_move_the_focus_to_their_panel() {
        let (mut tui, session) = bound();
        // Ignored rather than focusing a panel which is not on the screen.
        tui.handle_event(press(KeyCode::F(3)));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        for (n, expected) in [(1, Focus::Main), (3, Focus::Side), (2, Focus::Input)] {
            tui.handle_event(press(KeyCode::F(n)));
            assert_eq!(tui.focus, expected);
        }
    }

    #[test]
    fn a_side_bar_which_asks_for_the_focus_is_given_it_as_it_opens() {
        // `history` is a list to walk, so the keys go to it without a ctrl-tab
        // first -- it is what the user just asked for.
        let mut tui = tui();
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));

        assert_eq!(tui.focus, Focus::Side);
    }

    #[test]
    fn a_side_bar_which_does_not_ask_for_the_focus_leaves_it_alone() {
        // `help` is a page read while the next command is typed, and typing it
        // must not need an esc first.
        let mut tui = tui();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));

        assert!(tui.shown.borrow().side_bar.is_some());
        assert_eq!(tui.focus, Focus::Input);
    }

    #[test]
    fn a_side_bar_left_open_does_not_take_the_focus_back() {
        // It is the opening which moves the focus, not the side bar being
        // there: once the user has moved the focus off it, the keys after that
        // have to stay where they were put while the side bar is still up.
        let mut tui = tui();
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));
        // Ctrl-tab rather than esc, which would close the side bar as well.
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Input);

        type_str(&mut tui, "x");
        assert_eq!(tui.focus, Focus::Input);
        assert_eq!(tui.prompt.input, "x");
        assert!(tui.shown.borrow().side_bar.is_some());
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
    fn q_closes_the_side_bar_only_while_it_has_the_focus() {
        // At the prompt q is a letter of a command, and typing `quit` must not
        // close the side bar on its first key.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");
        tui.handle_event(press(KeyCode::Char('q')));
        assert_eq!(tui.prompt.input, "q");
        assert!(session.lock().unwrap().has_sidebar());

        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Char('q')));
        assert_eq!(tui.focus, Focus::Input);
        assert!(!session.lock().unwrap().has_sidebar());
        assert_eq!(tui.prompt.input, "q");
    }

    #[test]
    fn tab_walks_the_candidates_once_a_cycle_is_open() {
        // Tab is what opened the cycle, so it is what the user presses again
        // for the next candidate. Taking the one on show and completing that
        // instead would leave the prompt on the first of them whatever they
        // pressed.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "highlight ");

        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "history ");
        // Round through the line as it stands, as the arrows go.
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "hi");
        assert!(tui.prompt.cycle.is_some());
    }

    #[test]
    fn shift_tab_walks_the_candidates_backwards() {
        // The other way round the list, for the candidate which has just gone
        // past. Shift is not one of the modifiers which are left alone, so it
        // arrives here as a key of its own.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));

        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.prompt.input, "hi");
        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.prompt.input, "history ");
    }

    #[test]
    fn a_pasted_line_replaces_the_placeholder_as_typing_does() {
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(Event::Paste("db".to_owned()));

        assert_eq!(tui.prompt.input, "search db");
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

        assert_eq!(tui.prompt.input, "search ");
        assert_eq!(tui.prompt.placeholder, 0);
    }

    #[test]
    fn typing_reaches_the_command_input_only_while_it_has_the_focus() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        for focus in [Focus::Main, Focus::Side] {
            tui.focus = focus;
            type_str(&mut tui, "abc");
            tui.handle_event(press(KeyCode::Enter));
            assert_eq!(tui.prompt.input, "", "{focus:?}");
            // Nor did the line which was never typed run.
            assert_eq!(tui.prompt.previous, "", "{focus:?}");
        }

        tui.focus = Focus::Input;
        type_str(&mut tui, "abc");
        assert_eq!(tui.prompt.input, "abc");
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
    fn every_key_but_the_ones_the_tui_keeps_reaches_the_side_bar() {
        // The side bar is handed the keys so that it can do its own things
        // with them, not just scroll; the two it never sees are the two the
        // user could not get out of the panel without.
        let (mut tui, session) = bound();
        let keys = show_side_bar(&tui, &session, "help", "one\ntwo");
        tui.focus = Focus::Side;

        tui.handle_event(press(KeyCode::Char('x')));
        tui.handle_event(press(KeyCode::Enter));
        // Modified keys reach it too: what a side bar makes of a chord is its
        // own business, unlike in the command input, where they are kept free.
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('f'),
            KeyModifiers::CONTROL,
        )));
        assert_eq!(
            *keys.lock().unwrap(),
            [
                KeyPress {
                    key: Key::Char('x'),
                    ctrl: false,
                    shift: false,
                },
                KeyPress {
                    key: Key::Enter,
                    ctrl: false,
                    shift: false,
                },
                KeyPress {
                    key: Key::Char('f'),
                    ctrl: true,
                    shift: false,
                },
            ]
        );

        // Shift and the arrows walk the session's history from the command
        // input, but the side bar's keys are the side bar's: it is told which
        // arrow, and that shift was on it, and makes of that what it likes.
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            keys.lock().unwrap().last(),
            Some(&KeyPress {
                key: Key::Up,
                ctrl: false,
                shift: true,
            })
        );

        // Esc closes the bar rather than reaching it, and ctrl-tab moves the
        // focus on, so neither is added to the list.
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::CONTROL,
        )));
        assert_eq!(tui.focus, Focus::Input);
        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
        assert_eq!(keys.lock().unwrap().len(), 4);
    }

    #[test]
    fn the_side_panel_moves_only_because_its_side_bar_asks_it_to() {
        // Scrolling is the panel's to do but the side bar's to ask for: one
        // which wants the arrows for something else keeps them.
        let (mut tui, session) = bound();
        {
            let mut session = session.lock().unwrap();
            session.show_sidebar(Box::new(DeafSidebar), &tui);
            tui.invalidate(session.view_state());
        }
        tui.focus = Focus::Side;
        assert_eq!(side_panel(&tui, 40, 18), ["one", "two", "three", "four"]);

        for _ in 0..3 {
            tui.handle_event(press(KeyCode::Down));
        }
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");
    }

    #[test]
    fn the_side_panel_pages_by_what_it_has_room_for() {
        // Four lines fit, so a page down starts at the line after the four on
        // show -- nothing is stepped over, and nothing is read twice.
        let (mut tui, session) = bound();
        let text = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\nnine\nten";
        show_side_bar(&tui, &session, "help", text);
        tui.focus = Focus::Side;
        side_panel(&tui, 40, 18);

        tui.handle_event(press(KeyCode::PageDown));
        assert_eq!(side_panel(&tui, 40, 18), ["five", "six", "seven", "eight"]);
        tui.handle_event(press(KeyCode::PageUp));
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

    /// The bold runs of each line of the screen which has any, the header's
    /// among them.
    fn bold_runs(tui: &Tui, width: u16, height: u16) -> Vec<Vec<String>> {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| tui.draw(frame)).unwrap();
        let buffer = terminal.backend().buffer();
        (0..height)
            .map(|y| {
                let mut runs = Vec::new();
                let mut run = String::new();
                for x in 0..width {
                    let cell = &buffer[(x, y)];
                    if cell.modifier.contains(Modifier::BOLD) {
                        run.push_str(cell.symbol());
                    } else if !run.is_empty() {
                        runs.push(std::mem::take(&mut run));
                    }
                }
                if !run.is_empty() {
                    runs.push(run);
                }
                runs
            })
            .filter(|runs: &Vec<String>| !runs.is_empty())
            .collect()
    }

    #[test]
    fn the_search_term_is_drawn_bold_where_it_was_found() {
        // Every place in a row, each in the column it was found in, and a cell
        // cut short by its column keeps what is left of a mark.
        let (tui, session) = bound();
        let content = Data {
            headers: vec!["h".to_owned(), "message".to_owned()],
            kind: DataKind::Table(Arc::new(display::Table {
                rows: vec![
                    vec!["x".to_owned(), "ab and ab".to_owned()],
                    vec!["ab".to_owned(), "none".to_owned()],
                    vec!["x".to_owned(), "plain".to_owned()],
                ],
                found: vec![vec![(1, 0..2), (1, 7..9)], vec![(0, 0..2)], Vec::new()],
            })),
        };
        show_content(&tui, &session, content);

        // The header is bold whatever was searched for, and the row with
        // nothing found in it has nothing in bold.
        let runs = bold_runs(&tui, 60, 20);
        assert_eq!(runs[1..], [vec!["ab", "ab"], vec!["ab"]]);
    }

    #[test]
    fn a_marked_cell_is_cut_at_its_first_line_break() {
        // A row is a line tall, so the text after the break would be run on
        // to the end of the first line if it were drawn at all.
        let (tui, session) = bound();
        let content = Data {
            headers: vec!["message".to_owned()],
            kind: DataKind::Table(Arc::new(display::Table {
                rows: vec![vec!["ab\nafter".to_owned()]],
                found: vec![vec![(0, 0..2)]],
            })),
        };
        show_content(&tui, &session, content);

        let screen = drawn(&tui, 60, 20);
        assert!(!screen.contains("after"), "{screen}");
        assert_eq!(bold_runs(&tui, 60, 20)[1], ["ab"]);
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
    fn the_selected_entry_of_the_history_is_drawn_marked() {
        // End to end: the number is marked with its padding, so the mark is a
        // block down the column the numbers make rather than a ragged one
        // around each of them, and the arrows move it.
        let mut tui = tui();
        type_str(&mut tui, "search one");
        tui.handle_event(press(KeyCode::Enter));
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));

        // The side bar has the focus as it opens, so the arrows are its own.
        assert_eq!(tui.focus, Focus::Side);
        assert_eq!(selected(&tui, 100, 20), "   0");

        tui.handle_event(press(KeyCode::Up));
        assert_eq!(selected(&tui, 100, 20), "   1");
        // The input panel is showing the same walk: entry 1 is where the
        // session started, one frame back of one.
        let input = input_panel(&tui, 100, 20);
        assert!(input.iter().any(|line| line.contains("1/1")), "{input:?}");

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui, 100, 20), "   0");
    }

    #[test]
    fn the_prompt_keeps_the_line_as_it_was_typed_whatever_the_history_keeps() {
        // Two lists of lines, and only one of them is tidied: the session's
        // frames say what it did, while the prompt's are the lines the user
        // typed, which up and down walk back through as a terminal's do.
        let mut tui = tui();
        run_lines(&mut tui, &["se   warn", "so time"]);

        assert_eq!(tui.prompt.history, ["se   warn", "so time"]);
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "so time");

        // The frames the session kept are the tidied ones, which is what a
        // walk through them shows above the prompt.
        tui.handle_event(press(KeyCode::Esc));
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, ..)| l.as_str()),
            Some("search warn")
        );
    }

    #[test]
    fn a_side_bar_with_nothing_selected_takes_the_last_one_s_mark_away() {
        // The selection is pushed to the view and kept there, so a side bar
        // which says nothing about one -- the help -- would otherwise be drawn
        // with the mark the history left behind.
        let mut tui = tui();
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));
        assert_eq!(selected(&tui, 100, 20), "   0");

        // Back to the command input, since the history side bar has the keys.
        tui.handle_event(ctrl_tab(true));
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));
        assert_eq!(selected(&tui, 100, 20), "");
    }

    #[test]
    fn shift_and_an_arrow_reaches_the_history_side_bar_as_the_arrow_does() {
        // Shift and the arrows walk the history from the command input; with
        // the side bar in front of the user they have to keep working there.
        let mut tui = tui();
        type_str(&mut tui, "search one");
        tui.handle_event(press(KeyCode::Enter));
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));

        tui.handle_event(shift_arrow(true));
        assert_eq!(selected(&tui, 100, 20), "   1");
        tui.handle_event(shift_arrow(false));
        assert_eq!(selected(&tui, 100, 20), "   0");
    }

    #[test]
    fn a_selected_row_is_kept_in_the_middle_of_the_panel() {
        // Four lines fit, so the selected one is drawn third: the middle of an
        // even number of rows is the row after the halfway line.
        let (tui, session) = bound();
        let text = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight";
        show_list_side_bar(&tui, &session, text, 4);

        assert_eq!(side_panel(&tui, 40, 18), ["three", "four", "five", "six"]);
    }

    /// The runs of `line` which are bold, and which reversed.
    fn styled(line: &Line) -> (Vec<String>, Vec<String>) {
        let with = |modifier| {
            line.spans
                .iter()
                .filter(|s| s.style.add_modifier.contains(modifier))
                .map(|s| s.content.to_string())
                .collect()
        };
        (with(Modifier::BOLD), with(Modifier::REVERSED))
    }

    #[test]
    fn part_of_a_line_can_be_bold_with_the_selection_over_it() {
        let selection = Selection {
            line: 0,
            columns: 2..6,
        };
        let lines = highlighted(
            "abcdefgh\nij",
            Some(&selection),
            &[],
            &[(0, 0..4), (1, 1..9)],
        );
        assert_eq!(
            styled(&lines[0]),
            (
                vec!["ab".to_owned(), "cd".to_owned()],
                vec!["cd".to_owned(), "ef".to_owned()]
            )
        );
        // A part running past the end of its line is bold as far as it goes.
        assert_eq!(styled(&lines[1]), (vec!["j".to_owned()], vec![]));
    }

    #[test]
    fn a_bold_part_follows_its_line_onto_the_lines_it_is_wrapped_into() {
        // `bbb ccc` bold, broken after `bbb`: bold on both lines, and in the
        // continuation after its indent.
        let fitted = wrap_lines("aaa bbb ccc", 7, 2);
        let bold = wrapped_bold(&fitted, &[(0, 4..11)]);
        assert_eq!(bold, [(0, 4..7), (1, 2..5)]);
        // Cut short, the dots are not part of what was bold.
        assert_eq!(truncated_bold("abcdefghij", 8, &[(0, 2..9)]), [(0, 2..4)]);
        assert_eq!(truncated_bold("abcdefghij", 8, &[(0, 5..9)]), []);
    }

    #[test]
    fn marked_lines_are_bold_and_the_selection_is_still_drawn_over_one() {
        // A marked line can be the one the keys are on too -- a target which
        // is in the filter and is selected -- and has to show as both.
        let selection = Selection {
            line: 1,
            columns: 0..1,
        };
        let lines = highlighted("a\nb\nc", Some(&selection), &[1, 2], &[]);
        assert!(!lines[0].style.add_modifier.contains(Modifier::BOLD));
        assert!(lines[1].style.add_modifier.contains(Modifier::BOLD));
        assert!(lines[2].style.add_modifier.contains(Modifier::BOLD));
        assert!(lines[1].spans.iter().any(
            |span| span.content == "b" && span.style.add_modifier.contains(Modifier::REVERSED)
        ));
    }

    #[test]
    fn a_selection_near_either_end_stops_rather_than_leaving_the_panel_empty() {
        // The middle is only where the selection sits while there is text both
        // sides of it; at the ends the panel stays full, since empty rows say
        // less than the lines they would replace.
        let (tui, session) = bound();
        let text = "one\ntwo\nthree\nfour\nfive\nsix";
        show_list_side_bar(&tui, &session, text, 0);
        assert_eq!(side_panel(&tui, 40, 18), ["one", "two", "three", "four"]);

        show_list_side_bar(&tui, &session, text, 5);
        assert_eq!(side_panel(&tui, 40, 18), ["three", "four", "five", "six"]);
    }

    #[test]
    fn a_text_shorter_than_the_panel_is_not_scrolled_for_its_selection() {
        let (tui, session) = bound();
        show_list_side_bar(&tui, &session, "one\ntwo", 1);

        assert_eq!(side_panel(&tui, 40, 18)[..2], ["one", "two"]);
    }

    #[test]
    fn a_list_too_wide_for_the_panel_is_cut_short_rather_than_wrapped() {
        // Wrapped, the rest of a long line would read as an entry of its own;
        // the mark is what says the line goes on past the panel.
        let (tui, session) = bound();
        let line = "   1 > filter level == info and more";
        show_list_side_bar(&tui, &session, line, 0);

        // A screen 100 wide leaves the side panel's text 29 columns, so the
        // line keeps 25 of its characters and says so with the mark.
        assert_eq!(side_panel(&tui, 100, 18)[0], "   1 > filter level == in...");
        // A page of the same text wraps instead, and keeps every word of it:
        // how to fit a line is the side bar's own say rather than the panel's.
        show_side_bar(&tui, &session, "page", line);
        let wrapped = side_panel(&tui, 100, 18);
        assert_eq!(wrapped[0], "   1 > filter level == info");
        assert_eq!(wrapped[1], "  and more");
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
    fn a_side_bar_which_tails_its_text_opens_at_the_end_of_it() {
        // Four lines fit.
        let (mut tui, session) = bound();
        show_tail_side_bar(&mut tui, &session, 6);
        assert_eq!(
            side_panel(&tui, 40, 18),
            ["line3", "line4", "line5", "line6"]
        );
    }

    #[test]
    fn a_side_bar_which_tails_its_text_keeps_the_newest_line_in_view() {
        let (mut tui, session) = bound();
        let text = show_tail_side_bar(&mut tui, &session, 6);
        side_panel(&tui, 40, 18);
        add_line(&text);
        add_line(&text);
        assert_eq!(
            side_panel_now(&tui, &session),
            ["line5", "line6", "line7", "line8"]
        );
    }

    #[test]
    fn a_side_bar_scrolled_away_from_its_end_stays_put_as_it_grows() {
        // The user is reading something further up; the lines arriving under
        // it must not drag it away.
        let (mut tui, session) = bound();
        let text = show_tail_side_bar(&mut tui, &session, 6);
        side_panel(&tui, 40, 18);
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(side_panel(&tui, 40, 18)[0], "line2");

        add_line(&text);
        assert_eq!(side_panel_now(&tui, &session)[0], "line2");
    }

    #[test]
    fn a_side_bar_scrolled_back_to_its_end_follows_it_again() {
        let (mut tui, session) = bound();
        let text = show_tail_side_bar(&mut tui, &session, 6);
        side_panel(&tui, 40, 18);
        tui.handle_event(press(KeyCode::Up));
        side_panel(&tui, 40, 18);
        tui.handle_event(press(KeyCode::Down));

        add_line(&text);
        assert_eq!(
            side_panel_now(&tui, &session),
            ["line4", "line5", "line6", "line7"]
        );
    }

    #[test]
    fn a_side_bar_which_tails_a_text_that_fits_starts_at_the_top() {
        let (mut tui, session) = bound();
        show_tail_side_bar(&mut tui, &session, 2);
        assert_eq!(side_panel(&tui, 40, 18)[..2], ["line1", "line2"]);
    }

    #[test]
    fn a_side_bar_shown_over_another_starts_where_it_starts() {
        // Shown by a command while the last one is still open, so the panel
        // is never closed in between to put the scroll back.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo\nthree\nfour\nfive\nsix");
        tui.focus = Focus::Side;
        side_panel(&tui, 40, 18);
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18)[0], "two");

        session
            .lock()
            .unwrap()
            .show_sidebar(Box::new(FakeSidebar::new("other", "alpha\nbeta")), &tui);
        tui.handle_event(Event::FocusGained);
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
            Some(SideBar {
                title: "help".to_owned(),
                text: "the help text".to_owned(),
                overflow: SidebarOverflow::WRAP,
                marked: Vec::new(),
                bold: Vec::new(),
                tails: false,
            })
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
        assert!(drawn.contains("Type `h` for help"), "{drawn}");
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

    /// Lines of tracing's JSON with an event in each of `paths` of span
    /// names, root first, each span carrying the field `n`.
    fn span_lines(paths: &[&[&str]]) -> Vec<String> {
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

    /// The spans view of a model of [`span_lines`], with `columns` on show.
    fn spans(columns: Vec<crate::cmd::Column>, paths: &[&[&str]]) -> Data {
        let lines = span_lines(paths);
        let state = State {
            columns,
            view: crate::session::ViewMode::Spans,
            ..State::default()
        };
        display::Cache::new().render(&Model::from_lines(lines), &state)
    }

    #[test]
    fn the_spans_view_draws_its_tree_in_a_column_headed_span_on_the_left() {
        // The span's own cells fill the columns it has a value for; the
        // message is an event's, so its column is left empty.
        let (tui, session) = bound();
        let columns = vec![
            crate::cmd::Column::Message,
            crate::cmd::Column::Field("n".to_owned()),
        ];
        show_content(&tui, &session, spans(columns, &[&["outer", "inner"]]));

        let panel = main_panel(&tui, 60, 20);
        let gap = " ".repeat(usize::from(COLUMN_GAP));
        // As wide as its widest line, and as the message column's heading,
        // there being no message in any span's row. The heading is the
        // `span` column's, with its arrow: the default sort is by it.
        let tree = "└─ inner (1) ▸".chars().count();
        let blank = |text: &str| " ".repeat(tree - text.chars().count());
        let message = " ".repeat("message".len());
        assert_eq!(
            panel[0],
            format!("span ▲{}{gap}message{gap}field(n)", blank("span ▲"))
        );
        assert_eq!(
            panel[1],
            format!("outer ▾{}{gap}{message}{gap}0", blank("outer ▾"))
        );
        assert_eq!(panel[2], format!("└─ inner (1) ▸{gap}{message}{gap}1"));
    }

    #[test]
    fn the_tree_column_is_at_least_as_wide_as_its_heading() {
        // Spans with names shorter than the heading would otherwise cut it
        // short.
        let (tui, session) = bound();
        let mut data = spans(vec![crate::cmd::Column::Message], &[&["a"]]);
        let DataKind::Tree(tree) = &mut data.kind else {
            panic!("not a tree");
        };
        Arc::make_mut(tree).heading = "span, sorted ▼".to_owned();
        show_content(&tui, &session, data);

        let panel = main_panel(&tui, 60, 20);
        let gap = " ".repeat(usize::from(COLUMN_GAP));
        assert_eq!(panel[0], format!("span, sorted ▼{gap}message"));
    }

    #[test]
    fn the_arrows_walk_the_spans_view_while_the_main_panel_has_the_focus() {
        let model = Model::from_lines(span_lines(&[&["a", "b", "c", "d"], &["x"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        // The tree's cell of the selected row: the row is selected whole.
        let selected = |tui: &Tui| {
            let row = selected(tui, 60, 20);
            row.trim().split("  ").next().unwrap().to_owned()
        };
        let window = || {
            let session = session.lock().unwrap();
            session.state.filter.as_ref().and_then(|f| f.span_window())
        };

        drawn(&tui, 60, 20);
        assert_eq!(selected(&tui), "a ▾");
        tui.focus = Focus::Input;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui), "a ▾", "the prompt has the focus");

        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui), "└─ c ▸");
        // Opening the deepest level moves the window down a level, in the
        // filter: straight away, since `c` has no events of its own to show
        // where it is.
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(window().as_deref(), Some("a.0"));
        let panel = main_panel(&tui, 60, 20);
        assert!(panel[1].starts_with("b "), "{panel:?}");
        assert_eq!(selected(&tui), "└─ c ▾");

        // And back up: `b` is open, so it closes first.
        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Left));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(window(), None);
        assert!(main_panel(&tui, 60, 20)[1].starts_with("a "));
    }

    #[test]
    fn tab_and_shift_tab_open_every_span_with_the_selected_one_s_name() {
        // Terminals send shift-tab as `BackTab`, so that is what has to
        // reach the tree, and not be taken as moving the focus.
        let model = Model::from_lines(span_lines(&[&["a", "b"], &["x", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Tab));
        let panel = main_panel(&tui, 60, 30);
        assert_eq!(panel[2], "└─ b (1)  07:04:38.000000");
        assert_eq!(panel[5], "x ▾       07:04:38.000001");
        assert_eq!(panel[6], "└─ b (1)  07:04:38.000001");
        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(main_panel(&tui, 60, 30)[4], "└─ b (1) ▸  07:04:38.000001");
        assert_eq!(tui.focus, Focus::Main);
    }

    #[test]
    fn right_opens_a_span_to_its_events_under_its_row() {
        let model = Model::from_lines(span_lines(&[&["a"], &["a", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;

        // Space and enter are not right: they are left free for something
        // else to be bound to.
        let before = main_panel(&tui, 60, 20);
        tui.handle_event(press(KeyCode::Char(' ')));
        tui.handle_event(press(KeyCode::Enter));
        assert_eq!(main_panel(&tui, 60, 20), before);

        // The event's row is drawn as in the events view, under no heading
        // of its own, with the tree carried on down beside it to `b`.
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..5],
            [
                "a (1)       07:04:38.000000-0000",
                "│           07:04:38.000000       m        info",
                "│",
                "└─ b (1) ▸  07:04:38.000001",
            ]
        );

        tui.handle_event(press(KeyCode::Right));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..3],
            ["a (1) ▸  07:04:38.000000-000001", ""]
        );

        // With shift, `b` goes the same way as `a`: round to its events.
        let shifted = |code| Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT));
        tui.handle_event(shifted(KeyCode::Right));
        tui.handle_event(shifted(KeyCode::Right));
        let panel = main_panel(&tui, 60, 20);
        assert_eq!(panel[4], "└─ b (1)  07:04:38.000001");
        assert_eq!(panel[5], "          07:04:38.000001         m        info");

        // Left is the same steps backwards.
        tui.handle_event(shifted(KeyCode::Left));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..4],
            [
                "a (1) ▾     07:04:38.000000-0000",
                "└─ b (1) ▸  07:04:38.000001",
                "",
            ]
        );
        tui.handle_event(shifted(KeyCode::Right));
        assert_eq!(main_panel(&tui, 60, 20), panel);
        tui.handle_event(press(KeyCode::Left));
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(main_panel(&tui, 60, 20), panel);
    }

    #[test]
    fn the_spans_view_and_a_side_bar_of_spans_move_together() {
        let model = Model::from_lines(span_lines(&[&["a", "b", "c"], &["x", "y"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        let tree_fold = |tui: &Tui| tui.span_nav.fold(&tui.shown_tree().unwrap());
        let side_fold = || session.lock().unwrap().sidebar_span_fold().unwrap();

        // Something collapsed in the tree before the side bar opens: the
        // side bar opens on the tree's, rather than the tree losing it.
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Left));
        tui.focus = Focus::Input;
        run_lines(&mut tui, &["navigate spans"]);
        assert_eq!(tui.focus, Focus::Side);
        assert_eq!(side_fold(), tree_fold(&tui));
        assert_eq!(side_fold().selected.as_deref(), Some("a.0 |> b.0"));
        assert!(
            side_panel(&tui, 60, 20)
                .iter()
                .any(|l| l.trim() == "└─ b ▸")
        );

        // The side bar's keys move the tree.
        tui.handle_event(press(KeyCode::Right));
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(
            tree_fold(&tui).selected.as_deref(),
            Some("a.0 |> b.0 |> c.0")
        );
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(tree_fold(&tui), side_fold());
        assert_eq!(tree_fold(&tui).selected.as_deref(), Some("x.0"));

        // And the tree's move the side bar.
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(side_fold(), tree_fold(&tui));
        assert_eq!(side_fold().selected.as_deref(), Some("a.0 |> b.0 |> c.0"));
        assert!(side_fold().collapsed.contains("x.0"));
    }

    #[test]
    fn a_side_bar_of_anything_but_spans_is_left_alone_by_the_spans_view() {
        let model = Model::from_lines(span_lines(&[&["a", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans", "navigate targets"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Left));
        assert!(!tui.spans_synced);
        assert_eq!(session.lock().unwrap().sidebar_span_fold(), None);
    }

    #[test]
    fn a_spans_view_with_nothing_on_show_draws_no_headings() {
        // As a table with no rows does not: the headings over nothing read as
        // a view still loading, and the status bar says why it is empty.
        let (tui, session) = bound();
        let mut empty = spans(vec![crate::cmd::Column::Message], &[&["a"]]);
        let DataKind::Tree(tree) = &mut empty.kind else {
            unreachable!("`spans` builds a tree")
        };
        Arc::get_mut(tree).unwrap().root.children.clear();
        show_content(&tui, &session, empty);

        assert!(!drawn(&tui, 60, 20).contains("message"));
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
        let data = table(headers, rows);
        let DataKind::Table(table) = &data.kind else {
            unreachable!("`table` builds a table")
        };
        column_widths(&data.headers, &table.rows, width).collect()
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
    fn groups_are_drawn_under_one_header_each_with_a_bold_heading_and_a_blank_after() {
        let (tui, session) = bound();
        let group = |description: &[&str], rows: &[&str]| {
            (
                description.iter().map(|d| (*d).to_owned()).collect(),
                Arc::new(display::Table {
                    rows: rows.iter().map(|r| vec![(*r).to_owned()]).collect(),
                    found: Vec::new(),
                }),
            )
        };
        let content = Data {
            headers: vec!["message".to_owned()],
            kind: DataKind::Grouped(vec![
                group(&["level = info", "target = a"], &["one", "two"]),
                group(&["level = warn", "target = b"], &["three"]),
            ]),
        };
        show_content(&tui, &session, content);

        // The heading is wider than the one column, and is drawn across the
        // panel rather than cut to it.
        assert_eq!(
            main_panel(&tui, 40, 30)[..8],
            [
                "message",
                "level = info, target = a",
                "one",
                "two",
                "",
                "level = warn, target = b",
                "three",
                "",
            ]
        );
        assert_eq!(
            bold_runs(&tui, 40, 30)[1..],
            [
                vec!["level = info, target = a"],
                vec!["level = warn, target = b"]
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
    fn a_shorter_table_is_shown_from_the_last_page_it_has() {
        // The scroll is where the last table left it, which the new one may
        // have no row at. The panel shows a full page ending at the last row
        // rather than the last row on its own: a filter which leaves three
        // events has to read as three events found.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        for _ in 0..10 {
            press_after_drawing(&mut tui, KeyCode::Down);
        }

        // Five rows fit, so a table of three fits whole and is shown from the
        // top however far down the last one was scrolled.
        show_content(&tui, &session, numbered(3));
        assert_eq!(
            main_panel(&tui, 40, 20)[..4],
            ["head", "row0", "row1", "row2"]
        );

        // One which is still longer than the panel keeps the scroll it can:
        // eight rows, five of them on show, so the last page starts at the
        // fourth.
        show_content(&tui, &session, numbered(20));
        for _ in 0..15 {
            press_after_drawing(&mut tui, KeyCode::Down);
        }
        show_content(&tui, &session, numbered(8));
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row3"]);
        // And the count says so: the last page starts at the fourth of eight.
        let screen = drawn(&tui, 40, 20);
        assert!(screen.contains(" 4 of 8 "), "{screen}");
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
    fn home_and_end_scroll_the_main_panel_to_its_first_and_last_pages() {
        // End stops with the last row at the foot of the panel, as scrolling
        // down does, rather than leaving the panel mostly empty.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        press_after_drawing(&mut tui, KeyCode::End);
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row15"]);
        press_after_drawing(&mut tui, KeyCode::Home);
        assert_eq!(main_panel(&tui, 40, 20)[..2], ["head", "row0"]);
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
    fn the_bottom_border_says_which_row_the_cursor_is_on() {
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        assert!(drawn(&tui, 40, 20).contains(" 1 of 20 "));

        press_after_drawing(&mut tui, KeyCode::PageDown);
        assert!(drawn(&tui, 40, 20).contains(" 6 of 20 "));
    }

    #[test]
    fn the_bottom_border_counts_the_selected_row_in_the_spans_view() {
        // The tree keeps its selection in the middle of the panel, so the
        // first row on show is not the one the cursor is on.
        let model = Model::from_lines(span_lines(&[&["a", "b", "c", "d"], &["x"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;
        drawn(&tui, 60, 20);
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Down));
        let screen = drawn(&tui, 60, 20);
        assert!(screen.contains(" 3 of 7 "), "{screen}");
        // `d` and its event are behind `c`'s mark, and are stepped over.
        tui.handle_event(press(KeyCode::Down));
        let screen = drawn(&tui, 60, 20);
        assert!(screen.contains(" 6 of 7 "), "{screen}");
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
        assert!(drawn.contains(" 1 of 3 "), "{drawn}");
    }

    #[test]
    fn a_table_with_no_rows_draws_no_headings() {
        // The headings say which columns are on show, which over no rows
        // reads as a table whose events have yet to arrive; the status bar
        // says why the panel is empty instead.
        let (tui, session) = bound();
        show_table(&tui, &session, &["head"], &[]);
        let empty = drawn(&tui, 40, 20);
        assert!(!empty.contains("head"), "{empty}");
        assert!(empty.contains("No events found"), "{empty}");

        // One row is enough for both to come back.
        show_table(&tui, &session, &["head"], &[&["row0"]]);
        let filled = drawn(&tui, 40, 20);
        assert!(filled.contains("head"), "{filled}");
        assert!(filled.contains("row0"), "{filled}");
    }

    #[test]
    fn an_empty_panel_is_left_unmarked() {
        // Nothing to scroll and nothing to count, for a table with no rows in
        // it and for the panels which are not tables at all.
        let (tui, session) = bound();
        for content in [table(&["head"], &[]), Data::default()] {
            show_content(&tui, &session, content);
            let drawn = drawn(&tui, 40, 20);
            assert!(!drawn.contains(THUMB), "{drawn}");
            assert!(!drawn.contains(" of "), "{drawn}");
        }
    }

    #[test]
    fn the_label_counts_the_rows_from_one() {
        assert_eq!(scroll_label(0, 20).unwrap(), " 1 of 20 ");
        assert_eq!(scroll_label(19, 20).unwrap(), " 20 of 20 ");
        // No rows, nothing to say.
        assert_eq!(scroll_label(0, 0), None);
    }

    #[test]
    fn the_arrows_walk_the_candidates_rather_than_the_rows_while_cycling() {
        // Up and down step the cycle in the command input, which is where the
        // focus is while one is open, so the rows stay where they are.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "export");
        assert_eq!(main_panel(&tui, 40, 20)[1], "row0");
    }

    /// A [`Tui`] over a session started on a file it is watching, and that
    /// session.
    fn watching(input: &str) -> (Tui, Arc<Mutex<Session>>) {
        let mut session = Session::new(
            InputSource::Files(vec![PathBuf::from(input)]),
            Model::new(),
            None,
        );
        session.set_watching(true);
        let session = Arc::new(Mutex::new(session));
        (Tui::new(Arc::clone(&session)), session)
    }

    #[test]
    fn the_status_bar_says_when_the_input_is_being_watched() {
        let (tui, _session) = watching("a.log");
        let drawn = drawn(&tui, 80, 16);

        assert!(drawn.contains("a.log (watching for changes)"), "{drawn}");
    }

    #[test]
    fn a_status_bar_with_no_room_for_the_long_mark_still_says_it() {
        // The mark is the last thing on the line, so a bar which is drawn as
        // it stands loses it over the edge -- which is the one thing on the
        // line the user cannot work out for themselves.
        let (tui, _session) = watching("some/rather/long/path/to/a.log");
        let drawn = drawn(&tui, 30, 16);

        assert!(drawn.contains("(watching)"), "{drawn}");
        assert!(!drawn.contains("for changes"), "{drawn}");
    }

    /// The status bar's middle line, as the bar of `width` columns draws it
    /// for an input which is or is not being watched.
    fn input_line(watching: bool, input: &str, width: u16) -> String {
        let mut session = Session::new(
            InputSource::Files(vec![PathBuf::from(input)]),
            Model::new(),
            None,
        );
        session.set_watching(watching);
        tui().input_line(&session.view_state().status, width)
    }

    #[test]
    fn the_status_bar_is_the_summary_the_input_and_the_message() {
        // The three the session hands out, in the bar's own order, with the
        // input line dressed by the view and the other two as they came.
        let (tui, session) = bound();
        let mut status = session.lock().unwrap().view_state().status.clone();
        status.set_message("done".to_owned());

        let text = tui.status_text(&status, 80);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines, ["Showing all events", "  <- No input", "done"]);
    }

    #[test]
    fn the_input_line_carries_the_watching_mark() {
        assert_eq!(
            input_line(true, "a.log", 80),
            "  <- a.log (watching for changes)"
        );
        assert_eq!(input_line(false, "a.log", 80), "  <- a.log");
    }

    #[test]
    fn an_input_line_which_just_fits_is_not_cut() {
        // Exactly the width, which is the case an off-by-one would cut.
        let full = "  <- a.log (watching for changes)";
        let width = u16::try_from(full.chars().count()).unwrap();
        assert_eq!(input_line(true, "a.log", width), full);
        // One column short of it: the long mark goes, and what is left is the
        // whole name with the short one -- there was room for that all along.
        assert_eq!(
            input_line(true, "a.log", width - 1),
            "  <- a.log (watching)"
        );
    }

    #[test]
    fn a_narrow_input_line_gives_up_the_name_rather_than_the_mark() {
        let line = input_line(true, "a.log", 20);
        assert_eq!(line, "  <- ... (watching)");
        assert!(line.chars().count() <= 20, "{line}");
    }

    #[test]
    fn a_bar_too_narrow_even_for_the_short_mark_still_says_it() {
        // Nothing useful can be drawn in this and nothing sensible cut to fit
        // it; what matters is that it comes to a string rather than a panic.
        // The name is cut away to the three dots saying so, the mark is kept
        // whatever it costs, and the panel's edge clips what is left.
        assert_eq!(input_line(true, "a.log", 4), "... (watching)");
    }

    /// The status bar's last line for a message `show` put there.
    fn shown_line(message: &str, width: u16) -> String {
        let mut status = Session::new(InputSource::None, Model::new(), None)
            .view_state()
            .status
            .clone();
        status.set_shown(message.to_owned());
        message_line(&status, width)
    }

    #[test]
    fn a_long_show_message_is_cut_short_and_says_where_the_rest_is() {
        let message = "Filter: level >= \"warn\" & target >>> app";
        // Exactly the width is the case an off-by-one would cut.
        let width = u16::try_from(message.chars().count()).unwrap();
        assert_eq!(shown_line(message, width), message);

        let line = shown_line(message, 30);
        assert_eq!(line, "Filter: level... (use `show`)");
        assert!(line.chars().count() <= 30, "{line}");
    }

    #[test]
    fn any_other_long_message_is_left_to_the_panel_to_clip() {
        // Only `show` has somewhere else the whole of it can be read.
        let mut status = Session::new(InputSource::None, Model::new(), None)
            .view_state()
            .status
            .clone();
        status.set_message("a message much too long for the bar".to_owned());
        assert_eq!(
            message_line(&status, 10),
            "a message much too long for the bar"
        );
    }

    #[test]
    fn an_unwatched_input_line_is_left_to_the_panel_to_clip() {
        // No mark to keep on the screen, so nothing is gained by cutting the
        // name here rather than letting the edge of the bar do it.
        assert_eq!(
            input_line(false, "a-very-long-file-name.log", 10),
            "  <- a-very-long-file-name.log"
        );
    }

    #[test]
    fn a_wake_brings_the_view_round_to_what_changed_under_it() {
        // What the thread rereading the input does instead of `invalidate`,
        // which it cannot call from off this thread. The wake says only that
        // something moved; reading the session again is the view's own part,
        // and this is it -- `wait_for_key` does the same with a terminal to
        // wait on.
        let (tui, session) = watching("a.log");
        let waker = tui.waker().unwrap();

        // Behind the view's back, as a reload lands.
        session
            .lock()
            .unwrap()
            .set_content(table(&["head"], &[&["new event"]]));
        assert!(!drawn(&tui, 40, 20).contains("new event"), "not yet read");

        waker.wake();
        assert!(tui.woken.take(), "the flag is what the loop looks at");
        tui.invalidate(session.lock().unwrap().view_state());
        assert!(drawn(&tui, 40, 20).contains("new event"));
    }

    #[test]
    fn a_wake_which_has_been_acted_on_is_not_acted_on_again() {
        // Taken rather than read: two reloads landing before the loop comes
        // round are one redraw, and the redraw which follows them must not be
        // followed by another for nothing.
        let tui = tui();
        let waker = tui.waker().unwrap();

        waker.wake();
        waker.wake();
        assert!(tui.woken.take());
        assert!(!tui.woken.take());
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
        tui.prompt.set_input("hello".to_owned());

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
        tui.prompt.set_input("hello".to_owned());

        assert!(drawn(&tui, 40, 16).contains("> hello"));
    }

    #[test]
    fn the_cursor_follows_the_text_it_is_in() {
        let mut tui = tui();
        tui.prompt.set_input("hello".to_owned());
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
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export", "echo"]));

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
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));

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
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));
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
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));

        for width in [1, 2, 3, 4, 5, 40] {
            drawn(&tui, width, 16);
        }
    }

    #[test]
    fn drawing_survives_a_terminal_too_small_for_the_layout() {
        // Every panel is squeezed to nothing at some point on the way down, and
        // the cursor still has to land somewhere inside the screen.
        let mut tui = tui();
        tui.prompt.set_input("a long command line".to_owned());

        let side_bar = SideBar {
            // Longer than the panel is wide, so the title is squeezed too.
            title: "a long side bar title".to_owned(),
            text: "side bar text".to_owned(),
            overflow: SidebarOverflow::WRAP,
            marked: vec![0],
            // Past the end of the line as well as in it, and no less so
            // once the line is wrapped or cut.
            bold: vec![(0, 2..40), (3, 0..1)],
            tails: false,
        };
        // Both ways of fitting the text, and the panel pinned to the end of a
        // text there is no room for at all.
        let listing = SideBar {
            overflow: SidebarOverflow::Truncate,
            ..side_bar.clone()
        };
        // A selection past the end of the text, which a panel squeezed to
        // nothing still has to draw without reaching for a line which is not
        // there.
        tui.set_sidebar_selection(Some(Selection {
            line: 40,
            columns: 0..4,
        }));
        for side_bar in [None, Some(side_bar), Some(listing)] {
            tui.shown.borrow_mut().side_bar = side_bar;
            for width in [1, 2, 10, 40] {
                for height in [1, 3, 8, 16] {
                    drawn(&tui, width, height);
                }
            }
        }
    }

    #[test]
    fn shift_up_and_down_walk_the_history_while_the_command_input_has_the_focus() {
        // Shift-up is a step back into the frames already run, so the first press
        // lands on the last of them rather than the one before it: nothing has
        // been walked to yet for it to step back from.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("sort time", 2, 2))
        );
        // Back at the oldest frame, which is where the session started: no
        // line reached it, so there is none to show beside it.
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("", 1, 2))
        );
        tui.handle_event(shift_arrow(false));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("sort time", 2, 2))
        );
    }

    #[test]
    fn the_frame_walked_to_is_drawn_above_the_prompt_with_how_far_it_is_through() {
        // In place of the line last run, which is the same part of the panel:
        // what the screen is showing is the frame, so the line which asked for
        // it is the one to have in view.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            "> search foo                        "
        );

        tui.handle_event(shift_arrow(true));
        // The indicator is against the right edge of the frame's own row.
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            "> sort time                      2/2"
        );
        // The oldest frame has no line which reached it, and the row is still
        // drawn: it is where the indicator says which frame is on the screen.
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            ">                                1/2"
        );
    }

    #[test]
    fn walking_the_history_leaves_the_line_being_typed_alone() {
        // The history is not the prompt's: a user who walks back to look at
        // what a command did must find the half-typed line still there.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);
        type_str(&mut tui, "sea");

        tui.handle_event(shift_arrow(true));
        assert_eq!(tui.prompt.input, "sea");
        assert_eq!(tui.prompt.cursor, 3);
        assert_eq!(input_panel(&tui, 40, 16)[1].trim_end(), "> sea");

        // And typing does not end the walk of the frames, which nothing the
        // user types reaches: the frame stays on the screen until a line runs.
        type_str(&mut tui, "rch");
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((1, 1)));
    }

    #[test]
    fn down_past_the_last_frame_leaves_the_history() {
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);

        tui.handle_event(shift_arrow(true));
        assert!(tui.history.is_some());
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history, None);
        // And the line last run is back above the prompt.
        assert_eq!(input_panel(&tui, 40, 16)[0].trim_end(), "> sort time");
    }

    #[test]
    fn ctrl_and_the_arrows_are_free_again() {
        // The history moved to shift, so ctrl and an arrow is a chord with
        // nothing bound to it: it walks neither the frames nor the lines.
        let (mut tui, _session) = bound();
        run_lines(&mut tui, &["sort time", "sort level"]);

        for up in [true, false] {
            let code = if up { KeyCode::Up } else { KeyCode::Down };
            tui.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL)));
        }

        assert_eq!(tui.history, None);
        assert_eq!(tui.prompt.input, "");
    }

    #[test]
    fn shift_up_at_the_first_frame_stays_on_it() {
        // Keeping no debt at the top: pressing up there must not have to be
        // undone by as many presses of down before anything moves.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        for _ in 0..5 {
            tui.handle_event(shift_arrow(true));
        }
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((1, 2)));
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((2, 2)));
    }

    #[test]
    fn shift_up_with_nothing_run_yet_does_nothing() {
        let mut tui = tui();
        tui.handle_event(shift_arrow(true));
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history, None);
    }

    #[test]
    fn esc_leaves_the_history_before_it_closes_the_side_bar() {
        // Two things answer to esc in the command input, and the walk is the
        // one the user is in the middle of; the side bar is still one more
        // press away.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time"]);
        show_side_bar(&tui, &session, "help", "text");

        tui.handle_event(shift_arrow(true));
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.history, None);
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }

    #[test]
    fn running_a_line_ends_the_walk() {
        // The line the user has just run is the one the panel has to show,
        // and it goes on the end of the history rather than into the middle
        // of where they had walked to.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);
        tui.handle_event(shift_arrow(true));
        tui.handle_event(shift_arrow(true));

        run_lines(&mut tui, &["sort level"]);
        assert_eq!(tui.history, None);
        assert_eq!(input_panel(&tui, 40, 16)[0].trim_end(), "> sort level");
    }

    #[test]
    fn a_cycle_takes_the_arrows_before_the_recall_does() {
        // Tab opens a list to step through with the same keys, and it is the
        // nearest of the three: the user is looking at the candidates.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);
        tui.prompt
            .complete_with(suggestions(&["s", "search ", "sort "]));

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "sort ");
        assert_eq!(tui.prompt.recall, None);
    }

    #[test]
    fn the_arrows_walk_the_lines_already_run() {
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "search foo");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "search foo");
        // And the session's history was never touched by any of it.
        assert_eq!(tui.history, None);
    }

    #[test]
    fn a_line_which_did_not_run_is_walked_to_as_well() {
        // The session keeps the frames commands made, so a line which named no
        // command left nothing there -- and that is the line a user most wants
        // back, to fix rather than type again.
        let mut tui = tui();
        run_lines(&mut tui, &["zzz", "sort time"]);
        assert_eq!(tui.prompt.history, ["zzz", "sort time"]);

        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "zzz");
    }

    #[test]
    fn the_arrows_reach_the_command_input_only_while_it_has_the_focus() {
        // They scroll whichever panel is being pointed at, as they always did.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time"]);
        show_side_bar(&tui, &session, "help", "text");

        for focus in [Focus::Main, Focus::Side] {
            tui.focus = focus;
            tui.handle_event(press(KeyCode::Up));
            assert_eq!(tui.prompt.input, "", "{focus:?}");
        }
    }

    #[test]
    fn the_arrows_start_at_the_frame_the_session_history_has_reached() {
        // Ctrl-up put that frame on the screen, so the line which ran it is
        // where the user is: the arrows carry on from there rather than from
        // the end of the list.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo", "sort level"]);
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, ..)| l.as_str()),
            Some("search foo")
        );

        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "search foo");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");
        // The frame is still the one on the screen: walking the lines is not
        // walking the frames.
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((3, 3)));
    }

    #[test]
    fn esc_unwinds_the_walk_then_the_frames_then_the_side_bar() {
        // Three things answer to esc in the command input, and each press
        // takes the nearest of them: the line the user is looking at, the
        // frame on the screen, and then the panel beside it.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time", "search foo"]);
        show_side_bar(&tui, &session, "help", "text");
        type_str(&mut tui, "so");
        tui.handle_event(shift_arrow(true));
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.prompt.input, "so");
        assert!(tui.history.is_some());
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.history, None);
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }
}
