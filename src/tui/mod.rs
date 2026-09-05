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

use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Block, Paragraph};
use ratatui::{DefaultTerminal, Frame};

/// Height of the status bar, in lines, borders included.
const STATUS_BAR_HEIGHT: u16 = 3;

/// Height of the command input panel, in lines, borders included.
const INPUT_HEIGHT: u16 = 5;

/// Width of the side panel, as a percentage of the screen width.
const SIDE_PANEL_PERCENT: u16 = 25;

/// The prompt drawn at the start of the command input.
const PROMPT: &str = "> ";

/// Run the TUI until the user quits.
///
/// Takes over the terminal, so it must only be called once the program is sure
/// it is going to run: anything which can fail on startup should have failed
/// before we get here.
pub fn run() -> Result<(), Vec<String>> {
    // Puts the terminal into raw mode and the alternate screen, and installs a
    // panic hook which restores both, so a panic below does not leave the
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

    let result = Tui::new().run(terminal);
    ratatui::restore();

    result.map_err(terminal_error)
}

/// Report a terminal failure in the same shape as the errors found on startup.
fn terminal_error(e: io::Error) -> Vec<String> {
    vec![format!("terminal: {e}")]
}

/// The state of the TUI.
struct Tui {
    /// The text typed into the command input, without the [`PROMPT`].
    input: String,
    /// Whether the side panel is shown alongside the main panel.
    side_panel: bool,
    /// Set when the user asks to quit, which ends the event loop.
    quit: bool,
}

impl Tui {
    fn new() -> Tui {
        Tui {
            input: String::new(),
            side_panel: false,
            quit: false,
        }
    }

    /// Draw, wait for an event, repeat, until the user quits.
    fn run(mut self, mut terminal: DefaultTerminal) -> io::Result<()> {
        while !self.quit {
            terminal.draw(|frame| self.draw(frame))?;
            self.handle_event(event::read()?);
        }

        Ok(())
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

        // The cursor follows the end of the typed text. Counting characters is
        // only right while the input is narrow enough to fit and plain enough
        // for one column per character; scrolling and wide characters are for
        // when the input actually does something.
        let typed = u16::try_from(self.input.chars().count()).unwrap_or(u16::MAX);
        let offset = u16::try_from(PROMPT.len())
            .unwrap_or(u16::MAX)
            .saturating_add(typed);
        let x = inner.x.saturating_add(offset).min(inner.right() - 1);
        frame.set_cursor_position((x, inner.y));
    }

    fn handle_event(&mut self, event: Event) {
        // Terminals which report key repeats and releases would otherwise type
        // each key more than once.
        if let Event::Key(key) = event
            && key.kind == KeyEventKind::Press
        {
            self.handle_key(key);
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }

        // Everything else goes to the command input, the only part of the TUI
        // which takes input. Modified keys are left alone, to keep them free
        // for commands bound later.
        let modified = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match key.code {
            KeyCode::Char(c) if !modified => self.input.push(c),
            KeyCode::Backspace if !modified => {
                self.input.pop();
            }
            // Nothing interprets commands yet, so submitting only clears the line.
            KeyCode::Enter if !modified => self.input.clear(),
            _ => {}
        }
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

    use super::*;

    fn screen(width: u16, height: u16, side_panel: bool) -> Screen {
        Screen::new(Rect::new(0, 0, width, height), side_panel)
    }

    /// A key press with no modifiers.
    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Feed key presses to a fresh [`Tui`], as the event loop would.
    fn typed(codes: &[KeyCode]) -> Tui {
        let mut tui = Tui::new();
        for &code in codes {
            tui.handle_event(press(code));
        }
        tui
    }

    /// Draw a [`Tui`] into a terminal of the given size, and give back what it
    /// looks like.
    fn drawn(tui: &Tui, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal.draw(|frame| tui.draw(frame)).unwrap();
        terminal.backend().to_string()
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

        // Backspacing an empty input is not an error.
        let tui = typed(&[KeyCode::Backspace]);
        assert_eq!(tui.input, "");
    }

    #[test]
    fn enter_clears_the_command_input() {
        let tui = typed(&[KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Enter]);
        assert_eq!(tui.input, "");
    }

    #[test]
    fn keys_with_nothing_bound_to_them_are_ignored() {
        let tui = typed(&[KeyCode::Char('a'), KeyCode::Up, KeyCode::F(2), KeyCode::Tab]);
        assert_eq!(tui.input, "a");
        assert!(!tui.quit);
        assert!(!tui.side_panel);
    }

    #[test]
    fn ctrl_c_quits() {
        let mut tui = Tui::new();
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('c'),
            KeyModifiers::CONTROL,
        )));

        assert!(tui.quit);
        // The `c` is not also typed into the command input.
        assert_eq!(tui.input, "");
    }

    #[test]
    fn other_modified_keys_are_left_free_for_later() {
        let mut tui = Tui::new();
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('a'), modifiers)));
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, modifiers)));
        }

        assert_eq!(tui.input, "");
        assert!(!tui.quit);
    }

    #[test]
    fn shifted_characters_are_typed() {
        let mut tui = Tui::new();
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.input, "A");
    }

    #[test]
    fn only_key_presses_are_acted_on() {
        let mut tui = Tui::new();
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
        let mut tui = Tui::new();
        assert!(!tui.side_panel);

        tui.toggle_side_panel();
        assert!(tui.side_panel);
        tui.toggle_side_panel();
        assert!(!tui.side_panel);
    }

    #[test]
    fn drawing_shows_every_panel() {
        let mut tui = Tui::new();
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
        let mut tui = Tui::new();
        tui.input = "hello".to_owned();

        assert!(drawn(&tui, 40, 16).contains("> hello"));
    }

    #[test]
    fn drawing_survives_a_terminal_too_small_for_the_layout() {
        // Every panel is squeezed to nothing at some point on the way down, and
        // the cursor still has to land somewhere inside the screen.
        let mut tui = Tui::new();
        tui.input = "a long command line".to_owned();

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
