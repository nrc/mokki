use ratatui::Frame;
use ratatui::widgets::Paragraph;

use super::Tui;
use super::screen::{Screen, panel_block};
use super::wrap::{truncate, wrap};
use crate::session::Status;

/// What the status bar's input line says before the input's own name.
const INPUT_PREFIX: &str = "  <- ";

/// The mark on the end of the status bar's input line for a session which is
/// rereading its input as it changes.
const WATCHING: &str = " (watching for changes)";

/// The same mark for a bar with no room for the long one; see
/// [`Tui::input_line`].
const WATCHING_SHORT: &str = " (watching)";

impl Tui {
    /// The status bar's three lines: what is being shown, what it is being
    /// read from, and what the session has to say about it.
    ///
    /// Put together here rather than by the session, which has the three
    /// strings but not the width they have to fit into.
    pub(super) fn status_text(&self, status: &Status, width: u16) -> String {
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

/// Draw the question of whether to run the command the session was saved
/// reading, with every other panel empty.
///
/// The command is wrapped and the bar grows to fit it: the user is agreeing to
/// run all of it, so none of it may be lost over the edge. It comes last, so
/// that one too long for the whole screen still leaves the choices on it.
pub(super) fn draw_confirm_run(frame: &mut Frame, status: &Status) {
    let area = frame.area();
    let width = panel_block().inner(area).width;
    let text = format!(
        "Run the command saved in the default session file? Only run if you trust the file. Yes/No/eXit:\n  {}",
        status.input().replace('\n', "\n  ")
    );
    let text = wrap(&text, width);
    let mut lines: Vec<&str> = text.lines().collect();

    let screen = Screen::asking(area, u16::try_from(lines.len()).unwrap_or(u16::MAX));
    let block = panel_block().title("Mökki");
    let rows = usize::from(block.inner(screen.status_bar).height);
    if lines.len() > rows {
        lines.truncate(rows);
        if let Some(last) = lines.last_mut() {
            *last = "  ... (too long to show)";
        }
    }
    frame.render_widget(
        Paragraph::new(lines.join("\n")).block(block),
        screen.status_bar,
    );
    frame.render_widget(panel_block(), screen.main_panel);
    frame.render_widget(panel_block(), screen.input);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::data::model::Model;
    use crate::input::InputSource;
    use crate::session::Session;
    use crate::tui::test_utils::*;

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
    fn the_question_is_all_there_is_on_the_screen() {
        let (tui, _session) = confirming("cargo run");
        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("Run the command saved"), "{drawn}");
        assert!(drawn.contains("y: run it, n: continue"), "{drawn}");
        assert!(drawn.contains("  cargo run"), "{drawn}");
        assert!(!drawn.contains("Showing all events"), "{drawn}");
        // Neither the prompt nor the marks of a panel with the focus.
        assert!(!drawn.contains('>'), "{drawn}");
        assert_eq!(cursor(&tui, 80, 16), None);
    }
    #[test]
    fn a_long_command_is_shown_whole_before_it_is_run() {
        // Long enough to need the room of both of the other panels.
        let command = format!("{}; rm -rf x", "word ".repeat(80));
        let (tui, _session) = confirming(&command);
        let text = drawn(&tui, 40, 20);
        assert_eq!(text.matches("word").count(), 80, "{text}");
        assert!(text.contains("; rm -rf x"), "{text}");

        // With no room for it all, the user is told that they are not seeing
        // it, and can still see how to turn it down.
        let text = drawn(&tui, 40, 12);
        assert!(text.contains("too long to show"), "{text}");
        assert!(text.contains("x: exit"), "{text}");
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
}
