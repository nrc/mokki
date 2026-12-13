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
    self, DisableBracketedPaste, EnableBracketedPaste, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::supports_keyboard_enhancement;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;
use ratatui::{DefaultTerminal, Frame};

use crate::data::display;
use crate::data::model::EventId;
use crate::session::{
    Breaks, CurrentSelection, Scroll, Selection, Session, SidebarOverflow, Status, View, ViewState,
    ViewWaker,
};

mod events;
mod main_panel;
mod prompt;
mod screen;
mod side_panel;
mod span_tree;
mod status_bar;
#[cfg(test)]
mod test_utils;
mod wrap;

use events::{Focus, SpansMoved};
use prompt::Prompt;
use screen::{Screen, panel_block};
use span_tree::SpanNav;
use status_bar::draw_confirm_run;

/// The state of the TUI: the crate's one [`View`].
pub struct Tui {
    /// The session being displayed, which every command typed here runs against.
    session: Arc<Mutex<Session>>,
    /// The command input: the line being typed, and everything which types,
    /// edits or completes it; see [`Prompt`].
    prompt: Prompt,
    /// Which panel the keys go to; see [`Focus`].
    focus: Focus,
    /// The row selected in the events and grouped views: the event it is, once
    /// the keys have moved and if it is one, and which of the rows it was.
    ///
    /// By event so that it holds as the table is rendered again and rows
    /// arrive in front of it, and by row for when the event is no longer on
    /// show; [`SpanNav`] keeps the spans view's the same way.
    selected: (Option<EventId>, usize),
    /// How many screen columns the main panel's table is scrolled to the right.
    scroll_x: u16,
    /// What [`Tui::scroll_x`] becomes on a step left and on a step right.
    ///
    /// Left here by the last frame, as [`Tui::body_height`] is: only drawing
    /// knows how wide the columns came out.
    x_steps: Cell<(u16, u16)>,
    /// What of the spans view's tree is open, and which span is selected: what
    /// the arrows move in that view rather than [`Tui::selected`]. Kept while the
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
    /// Kept for how far a page is. Only drawing knows how tall the panel is,
    /// and a frame is drawn before every key is read, so what it leaves here is
    /// what the next key press works from.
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
    /// What a side bar has asked to be selected in the main panel, for the end
    /// of the key it asked in: it arrives as [`Tui::sidebar_selection`] does.
    picked: Cell<Option<CurrentSelection>>,
    /// What the session last said to draw; see [`Shown`].
    shown: RefCell<Shown>,
    /// The widest cell in each of the main panel's columns, before they are
    /// fitted to the panel, and what they were measured under. Kept so that
    /// the columns hold still as more of the input arrives; see
    /// `Tui::laid_out`.
    widths: RefCell<Option<(WidthsKey, Vec<usize>)>>,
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
    /// What `s` in the main panel last un-squashed, which a second `s` squashes
    /// again -- but only straight after: any other key leaves it un-squashed.
    unsquashed: Vec<CurrentSelection>,
}

/// What the main panel's columns were measured under: the [`Shown::layout`],
/// and whether the spans view showed its root.
type WidthsKey = (u64, bool);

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
    /// See [`ViewState::confirm_run`].
    confirm_run: bool,
    /// See [`ViewState::layout`].
    layout: u64,
}

impl Shown {
    fn new(state: &ViewState) -> Shown {
        Shown {
            content: state.content.clone(),
            status: state.status.clone(),
            side_bar: state.side_bar.as_deref().map(|side_bar| SideBar {
                title: side_bar.title(),
                text: side_bar.display(),
                overflow: side_bar.overflow(),
                cut: side_bar.cut(),
                marked: side_bar.marked(),
                bold: side_bar.bold(),
                breaks: side_bar.breaks(),
                tails: side_bar.tails(),
            }),
            input_message: state.input_message.clone(),
            confirm_run: state.confirm_run,
            layout: state.layout,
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
    /// The lines cut short where the rest are wrapped; see
    /// [`SidebarController::cut`].
    cut: Range<usize>,
    /// The lines drawn picked out; see [`SidebarController::marked`].
    marked: Vec<usize>,
    /// The parts of lines drawn in bold; see [`SidebarController::bold`].
    bold: Vec<(usize, Range<usize>)>,
    /// Where its lines are broken rather than cut short; see
    /// [`SidebarController::breaks`].
    breaks: Vec<Breaks>,
    /// Whether it starts at the end of its text; see
    /// [`SidebarController::tails`].
    tails: bool,
}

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
            selected: (None, 0),
            scroll_x: 0,
            x_steps: Cell::new((0, 0)),
            span_nav: SpanNav::default(),
            spans_moved: None,
            spans_synced: false,
            scroll_side: Cell::new(None),
            sidebar_selection: RefCell::new(None),
            picked: Cell::new(None),
            side_extent: Cell::new((0, 0)),
            body_height: Cell::new(0),
            shown: RefCell::new(shown),
            widths: RefCell::new(None),
            woken: Arc::new(Woken::default()),
            history: None,
            unsquashed: Vec::new(),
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
    fn wait_for_key(&mut self) -> io::Result<bool> {
        while !event::poll(TICK)? {
            if self.woken.take() {
                self.catch_up();
                return Ok(false);
            }
        }

        Ok(true)
    }

    /// Take in what has been read into the session since it was last drawn.
    ///
    /// Everything a reload changed is in the session already, and this is the
    /// view's own thread -- the one place `invalidate` can be called from. A
    /// command's events are not read by a thread of their own, but here.
    fn catch_up(&mut self) {
        let mut session = self.session();
        session.read_command();
        session.refresh_sidebar(self);
        self.invalidate(session.view_state());
        let model_replaced = session.take_model_replaced();
        drop(session);
        if model_replaced {
            self.forget_ids();
        }
        self.sync_current();
    }

    fn draw(&self, frame: &mut Frame) {
        let shown = self.shown.borrow();
        if shown.confirm_run {
            return draw_confirm_run(frame, &shown.status);
        }
        let screen = Screen::new(frame.area(), shown.side_bar.is_some());

        // Unwrapped, unlike the side bar: `status_text` gives exactly the
        // three lines the bar is tall, so wrapping a long one would push the
        // lines below it off the bar altogether. A line too wide for the
        // screen is truncated instead.
        let block = panel_block().title("Mökki");
        let text = self.status_text(&shown.status, block.inner(screen.status_bar).width);
        frame.render_widget(Paragraph::new(text).block(block), screen.status_bar);
        self.draw_main(frame, screen.main_panel, &shown.content, shown.layout);
        if let Some((area, side_bar)) = screen.side_panel.zip(shown.side_bar.as_ref()) {
            self.draw_side(frame, area, side_bar);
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
}

/// Where the side panel's first row is after one step of `by`, from `offset`.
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

    fn select_in_main(&self, item: CurrentSelection) {
        self.picked.set(Some(item));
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
    use ratatui::crossterm::event::KeyCode;

    use super::*;
    use crate::session::Completion;
    use crate::tui::test_utils::*;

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
            assert!(drawn.contains("Mökki"), "{drawn}");
            assert!(!drawn.contains("> Mökki <"), "{drawn}");
        }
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
    #[test]
    fn the_view_is_woken_for_what_was_printed_before_it_could_be() {
        let (tui, session) = bound();
        crate::session::wake_on_output(&session.lock().unwrap(), &tui);
        assert!(tui.woken.take());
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
        assert!(full_width.contains("Mökki"), "{full_width}");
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
    #[test]
    fn a_line_too_long_for_the_panel_is_scrolled_to_the_cursor_as_it_is_typed() {
        // 20 columns leaves the line 14, after the border, the padding and the
        // prompt, and the cursor has the last of them.
        let mut tui = tui();
        for c in "abcdefghijklmnopqrst".chars() {
            type_str(&mut tui, &c.to_string());
            drawn(&tui, 20, 16);
        }
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > hijklmnopqrst  │"), "{screen}");
        assert_eq!(cursor(&tui, 20, 16).unwrap().x, 17);

        // Deleting from the end brings the start back rather than leaving room
        // after a line which would fill it.
        for _ in 0..7 {
            tui.handle_event(press(KeyCode::Backspace));
        }
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > abcdefghijklm  │"), "{screen}");
    }
    #[test]
    fn typing_where_the_user_has_scrolled_back_to_does_not_scroll_away_again() {
        let mut tui = tui();
        type_str(&mut tui, "abcdefghijklmnopqrst");
        drawn(&tui, 20, 16);

        // Nothing moves but the cursor until it gets to the edge.
        for _ in 0..13 {
            tui.handle_event(press(KeyCode::Left));
        }
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > hijklmnopqrst  │"), "{screen}");
        tui.handle_event(press(KeyCode::Left));
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > ghijklmnopqrst │"), "{screen}");

        tui.handle_event(press(KeyCode::Home));
        drawn(&tui, 20, 16);
        type_str(&mut tui, "xy");
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > xyabcdefghijkl │"), "{screen}");
        assert_eq!(cursor(&tui, 20, 16).unwrap().x, 6);

        // A shorter line in its place is not left scrolled out of sight.
        tui.handle_event(press(KeyCode::End));
        drawn(&tui, 20, 16);
        tui.prompt.set_input("short".to_owned());
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > short "), "{screen}");
    }
    #[test]
    fn the_end_of_a_long_completion_is_what_is_shown() {
        let mut tui = tui();
        tui.prompt
            .complete_with(suggestions(&["", "abcdefghijklmnopqrst", "b"]));
        // Clear of the indicator, rather than under it.
        let screen = drawn(&tui, 20, 16);
        assert!(screen.contains("│ > lmnopqrst "), "{screen}");
        assert!(screen.contains(" 1/3 │"), "{screen}");

        tui.handle_event(press(KeyCode::Esc));
        tui.prompt.complete_with(Completion::Placeholder(
            "abcdefghijklmnop<TERM?>".to_owned(),
            7,
        ));
        assert_eq!(selected(&tui, 20, 16), "<TERM?>");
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
            cut: 0..0,
            marked: vec![0],
            // Past the end of the line as well as in it, and no less so
            // once the line is wrapped or cut.
            bold: vec![(0, 2..40), (3, 0..1)],
            breaks: vec![Breaks {
                line: 0,
                at: vec![5, 9],
                prefix: "| ".to_owned(),
            }],
            tails: false,
        };
        // Both ways of fitting the text, and the panel pinned to the end of a
        // text there is no room for at all.
        let listing = SideBar {
            overflow: SidebarOverflow::Truncate,
            cut: 0..0,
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
}
