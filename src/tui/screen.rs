//! Where each panel goes, and the frame drawn around it.
//!
//! The heights here are of the text inside a panel; the border the block adds
//! is outside that, which is why every one of them is asked for separately.

use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::widgets::{Block, Padding};

/// Height of the status bar's text, in lines. The border is outside it, so
/// the bar takes [`BORDER_HEIGHT`] rows more than this on the screen.
const STATUS_BAR_HEIGHT: u16 = 3;

/// Height of the command input's text, in lines, the border again outside it.
const INPUT_HEIGHT: u16 = 5;

/// The rows a panel's border costs: one along the top and one along the
/// bottom.
const BORDER_HEIGHT: u16 = 2;

/// Width of the side panel, as a percentage of the screen width.
const SIDE_PANEL_PERCENT: u16 = 33;

/// The block every panel is drawn in.
///
/// The padding keeps the text a space clear of the side borders; it comes out
/// of the panel's width rather than adding to it, so the layout is unaffected.
pub(super) fn panel_block() -> Block<'static> {
    Block::bordered().padding(Padding::horizontal(1))
}

/// A panel's border label, marked according to whether the panel has the
/// focus.
///
/// The marks are what says where the keys are going, so an untitled panel gets
/// them too, with nothing between them. A panel which has no focus to take --
/// the status bar -- keeps its plain title instead, so the marks are never
/// missing from something which could have had them.
///
/// The unfocused form is as wide as the focused one, so that the title does not
/// shuffle along the border as the focus moves.
pub(super) fn panel_title(title: &str, focused: bool) -> String {
    match (focused, title.is_empty()) {
        (true, true) => " >< ".to_owned(),
        (true, false) => format!(" > {title} < "),
        (false, true) => "    ".to_owned(),
        (false, false) => format!("   {title}   "),
    }
}

/// Where each part of the TUI is drawn, for one size of terminal.
///
/// The status bar and the command input are fixed height and full width; the
/// main panel takes whatever is left, either alone or beside the side panel.
pub(super) struct Screen {
    pub(super) status_bar: Rect,
    pub(super) main_panel: Rect,
    /// `None` while the side panel is hidden.
    pub(super) side_panel: Option<Rect>,
    pub(super) input: Rect,
}

impl Screen {
    pub(super) fn new(area: Rect, side_panel: bool) -> Screen {
        // The two heights count text only, so each bar asks the layout for its
        // border as well; the main panel keeps whatever is left.
        let [status_bar, body, input] = Layout::vertical([
            Constraint::Length(STATUS_BAR_HEIGHT + BORDER_HEIGHT),
            Constraint::Fill(1),
            Constraint::Length(INPUT_HEIGHT + BORDER_HEIGHT),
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

impl Screen {
    /// The layout while the status bar asks a question `lines` tall: the
    /// other panels are empty, so they give way to it however long it is.
    pub(super) fn asking(area: Rect, lines: u16) -> Screen {
        let [status_bar, main_panel, input] = Layout::vertical([
            Constraint::Length(lines.max(STATUS_BAR_HEIGHT).saturating_add(BORDER_HEIGHT)),
            Constraint::Fill(1),
            // Weaker than a `Length`, so it is this which is squeezed.
            Constraint::Max(INPUT_HEIGHT + BORDER_HEIGHT),
        ])
        .areas(area);

        Screen {
            status_bar,
            main_panel,
            side_panel: None,
            input,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screen(width: u16, height: u16, side_panel: bool) -> Screen {
        Screen::new(Rect::new(0, 0, width, height), side_panel)
    }

    #[test]
    fn the_bars_are_full_width_and_the_main_panel_takes_the_rest() {
        let screen = screen(80, 24, false);

        // The two heights are of the text in each bar, so each takes
        // `BORDER_HEIGHT` rows more than that on the screen: 5 and 7 of the 24.
        assert_eq!(
            screen.status_bar,
            Rect::new(0, 0, 80, STATUS_BAR_HEIGHT + BORDER_HEIGHT)
        );
        assert_eq!(
            screen.input,
            Rect::new(0, 17, 80, INPUT_HEIGHT + BORDER_HEIGHT)
        );
        assert_eq!(screen.main_panel, Rect::new(0, 5, 80, 12));
        assert_eq!(screen.side_panel, None);
    }

    #[test]
    fn the_side_panel_takes_its_share_of_the_width_on_the_right() {
        let with_side = screen(80, 24, true);
        let without = screen(80, 24, false);

        // 33% of 80 columns, rounded down, and the other 54 for the main panel.
        assert_eq!(with_side.main_panel, Rect::new(0, 5, 54, 12));
        assert_eq!(with_side.side_panel, Some(Rect::new(54, 5, 26, 12)));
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
        // Exactly enough room for the two bars, borders and all, and nothing
        // else.
        let height = STATUS_BAR_HEIGHT + INPUT_HEIGHT + 2 * BORDER_HEIGHT;
        let screen = screen(80, height, false);

        assert_eq!(screen.status_bar.height, STATUS_BAR_HEIGHT + BORDER_HEIGHT);
        assert_eq!(screen.input.height, INPUT_HEIGHT + BORDER_HEIGHT);
        assert_eq!(screen.main_panel.height, 0);
    }

    #[test]
    fn a_focused_panel_is_marked_on_its_border() {
        // The marks close around the title, and around nothing at all on the
        // panels which have no title to close around.
        assert_eq!(panel_title("help", true), " > help < ");
        assert_eq!(panel_title("", true), " >< ");
    }

    #[test]
    fn an_unfocused_panel_keeps_the_room_the_marks_took() {
        // Same width as the focused form, so the title stays where it is on
        // the border as the focus comes and goes.
        assert_eq!(
            panel_title("help", false).len(),
            panel_title("help", true).len()
        );
        assert_eq!(panel_title("help", false), "   help   ");
        assert_eq!(panel_title("", false), "    ");
    }

    #[test]
    fn the_bars_fit_their_text_inside_their_borders() {
        // What the heights are for: the status bar's three lines and the
        // input's five are what is left after the block takes its border, so
        // neither has to be drawn over.
        let screen = screen(80, 24, false);

        assert_eq!(
            panel_block().inner(screen.status_bar).height,
            STATUS_BAR_HEIGHT
        );
        assert_eq!(panel_block().inner(screen.input).height, INPUT_HEIGHT);
    }
}
