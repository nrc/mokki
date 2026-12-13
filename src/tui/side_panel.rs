use std::collections::{HashMap, HashSet};
use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;

use super::events::Focus;
use super::screen::{panel_block, panel_title};
use super::wrap::{Fitted, broken_lines, kept, truncate, wrap_lines};
use super::{SideBar, Tui, centred, scrolled, styled_line};
use crate::session::{Scroll, Selection, SidebarOverflow};

impl Tui {
    /// Draw a side bar into the side panel. The panel is labelled, since
    /// what is in it changes: the label is the controller's own title, so a
    /// side bar names itself.
    pub(super) fn draw_side(&self, frame: &mut Frame, area: Rect, side_bar: &SideBar) {
        // Fitted to the panel here rather than by the controller, which
        // never learns how wide the panel it fills is, and rather than by
        // `Paragraph`, whose own wrapping has no hanging indent to offer.
        // The block has already taken its border and padding out of
        // `inner`, so that width is the columns the text really gets.
        let block = panel_block().title(panel_title(&side_bar.title, self.focus == Focus::Side));
        let inner = block.inner(area);
        let fitted = match side_bar.overflow {
            SidebarOverflow::Wrap { indent } => {
                wrap_lines(&side_bar.text, inner.width, indent, &side_bar.cut)
            }
            SidebarOverflow::Truncate => {
                broken_lines(&side_bar.text, inner.width, &side_bar.breaks)
            }
        };
        let rows: Vec<&str> = fitted.iter().map(|f| f.text.as_str()).collect();
        let rows = rows.join("\n");
        let bold = wrapped_bold(&fitted, &side_bar.bold);
        // Which leaves a wrapped line alone, since it fits.
        let text = truncate(&rows, inner.width);
        let bold = truncated_bold(&rows, inner.width, &bold);
        let marked: Vec<usize> = fitted
            .iter()
            .enumerate()
            .filter(|(_, f)| side_bar.marked.contains(&f.line))
            .map(|(row, _)| row)
            .collect();
        let lines = text.lines().count();
        self.side_extent.set((lines, inner.height));

        // Clamped again here, and not only where the keys move it: the
        // side bar can be replaced by a shorter one while the scroll stays
        // where it was, which would otherwise leave the panel empty.
        let selection = self
            .sidebar_selection
            .borrow()
            .as_ref()
            .map_or_else(Vec::new, |s| fitted_selection(&fitted, s));
        let offset = match selection.first() {
            // A line wrapped onto more rows than there are below the middle is
            // moved up until the last of them is on show.
            Some(selection) => {
                let first = selection.line;
                let line = fitted[first].line;
                let rows = fitted[first..].iter().take_while(|f| f.line == line);
                let end = first + rows.count();
                centred(first, inner.height, lines)
                    .max(end.saturating_sub(usize::from(inner.height)))
                    .min(first)
            }
            None => self.side_offset(side_bar.tails, lines, inner.height),
        };
        // Cut to what is on show here, since `Paragraph` cannot scroll past
        // `u16::MAX` lines.
        let shown: Vec<Line> = highlighted(&text, &selection, &marked, &bold)
            .into_iter()
            .skip(offset)
            .take(usize::from(inner.height))
            .collect();
        frame.render_widget(Paragraph::new(shown).block(block), area);
    }

    /// Move the side panel by one step of whatever the side bar's controller
    /// has asked for, as far as its text allows.
    ///
    /// The controller says which way and how far in its own terms; how far
    /// that is in lines, and whether there are any to move through, is known
    /// only here -- the text is wrapped and the panel measured while drawing.
    pub(super) fn scroll_side(&self, by: Scroll) {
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
    selection: &[Selection],
    marked: &[usize],
    bold: &[(usize, Range<usize>)],
) -> Vec<Line<'static>> {
    let bold = by_line(bold);
    let marked: HashSet<usize> = marked.iter().copied().collect();
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let selected = selection.iter().find(|s| s.line == i);
            let line = match (selected, bold.get(&i)) {
                (None, None) => Line::raw(line.to_owned()),
                (selected, bold) => styled_line(
                    line,
                    selected.map(|s| &s.columns),
                    bold.map_or(&[], Vec::as_slice),
                ),
            };
            match marked.contains(&i) {
                true => line.bold(),
                false => line,
            }
        })
        .collect()
}

/// The bold parts of the lines a side bar wrote, moved onto the lines they
/// were wrapped into -- a part broken across two of them is bold on both.
fn wrapped_bold(fitted: &[Fitted], bold: &[(usize, Range<usize>)]) -> Vec<(usize, Range<usize>)> {
    let bold = by_line(bold);
    let mut moved = Vec::new();
    for (row, fitted) in fitted.iter().enumerate() {
        let end = fitted.start + fitted.text.chars().count().saturating_sub(fitted.indent);
        for range in bold.get(&fitted.line).into_iter().flatten() {
            let (from, to) = (range.start.max(fitted.start), range.end.min(end));
            if from < to {
                let shift = |at: usize| at - fitted.start + fitted.indent;
                moved.push((row, shift(from)..shift(to)));
            }
        }
    }
    moved
}

/// The selection, written against the side bar's lines, moved onto the rows
/// of `fitted` it is drawn on: the one its first column is on, and those after
/// it which a line broken in the middle of it carries on onto.
fn fitted_selection(fitted: &[Fitted], selection: &Selection) -> Vec<Selection> {
    let columns = &selection.columns;
    let rows: Vec<(usize, &Fitted)> = fitted
        .iter()
        .enumerate()
        .filter(|(_, f)| f.line == selection.line)
        .collect();
    let Some(first) = rows.iter().rposition(|(_, f)| f.start <= columns.start) else {
        return Vec::new();
    };
    rows[first..]
        .iter()
        .enumerate()
        .take_while(|(i, (_, f))| *i == 0 || f.start < columns.end)
        .map(|(_, &(row, f))| {
            let end = f.start + f.text.chars().count() - f.indent;
            let shift = |at: usize| (at + f.indent).saturating_sub(f.start);
            let from = shift(columns.start.max(f.start));
            Selection {
                line: row,
                columns: from..shift(columns.end.min(end)).max(from),
            }
        })
        .collect()
}

/// The bold parts of lines, gathered by the line each is on.
fn by_line(bold: &[(usize, Range<usize>)]) -> HashMap<usize, Vec<Range<usize>>> {
    let mut lines: HashMap<usize, Vec<Range<usize>>> = HashMap::new();
    for (line, range) in bold {
        lines.entry(*line).or_default().push(range.clone());
    }
    lines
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
#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ratatui::crossterm::event::{Event, KeyCode};
    use ratatui::style::Modifier;

    use super::*;
    use crate::data::model::Model;
    use crate::input::InputSource;
    use crate::session::{Breaks, Key, Session, SidebarController, View};
    use crate::tui::test_utils::*;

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

        fn on_press(&mut self, key: Key, _session: &mut Session, view: &dyn View) {
            let by = match key {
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
    #[test]
    fn a_wrapped_side_bar_can_have_lines_cut_short() {
        let fitted = wrap_lines("aaa bbb\nccc ddd eee\nfff ggg", 6, 2, &(1..2));
        let rows: Vec<&str> = fitted.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(rows, ["aaa", "  bbb", "ccc ddd eee", "fff", "  ggg"]);
    }
    #[test]
    fn a_detail_longer_than_half_the_panel_is_shown_to_its_end() {
        // The last field wraps onto more rows than there are below the middle
        // of the panel, and there is nothing after it to move down to.
        let long = "word ".repeat(60);
        let line = format!(r#"{{"level":"INFO","fields":{{"a":1,"long":"{long}end"}}}}"#);
        let session = Session::new(InputSource::None, Model::from_lines([line]), None);
        let mut tui = Tui::new(Arc::new(Mutex::new(session)));
        run_lines(&mut tui, &["view events", "detail"]);
        tui.handle_event(press(KeyCode::End));
        let panel = side_panel(&tui, 150, 28);
        assert!(
            panel.iter().any(|l| l.starts_with("field(long):")),
            "{panel:?}"
        );
        assert!(panel.iter().any(|l| l.ends_with("end")), "{panel:?}");
    }
    #[test]
    fn a_wide_word_starts_beside_its_name_when_the_next_line_has_no_more_room() {
        let fitted = wrap_lines("url:  abcdefgh ij", 10, 6, &(0..0));
        let rows: Vec<&str> = fitted.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(rows, ["url:  abcd", "      efgh", "      ij"]);
        // The next line has more room than is left after a longer name.
        let fitted = wrap_lines("longer: abcdefgh", 12, 6, &(0..0));
        let rows: Vec<&str> = fitted.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(rows, ["longer:", "      abcdef", "      gh"]);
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

        fn on_press(&mut self, _key: Key, _session: &mut Session, _view: &dyn View) {}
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
    #[test]
    fn a_selection_past_the_lines_a_paragraph_can_scroll_to_is_drawn() {
        let (tui, session) = bound();
        let text: Vec<String> = (0..70_000).map(|i| i.to_string()).collect();
        show_list_side_bar(&tui, &session, text.join("\n").leak(), 69_999);
        assert_eq!(side_panel(&tui, 40, 18).last().unwrap(), "69999");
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
        let lines = highlighted("abcdefgh\nij", &[selection], &[], &[(0, 0..4), (1, 1..9)]);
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
        let fitted = wrap_lines("aaa bbb ccc", 7, 2, &(0..0));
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
        let lines = highlighted("a\nb\nc", &[selection], &[1, 2], &[]);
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
    fn a_list_line_with_breaks_is_broken_at_them_and_the_selection_follows() {
        // The selection is written against the side bar's lines, so once a
        // line is broken in two, the ones under it are drawn a row further
        // down than they are numbered.
        let tui = tui();
        tui.shown.borrow_mut().side_bar = Some(SideBar {
            title: "list".to_owned(),
            text: "one\n├─ aaaaaaaa, bbbbbbbb, cccccccc, dddddddd\ntwo".to_owned(),
            overflow: SidebarOverflow::Truncate,
            cut: 0..0,
            marked: Vec::new(),
            bold: Vec::new(),
            breaks: vec![Breaks {
                line: 1,
                at: vec![13, 23, 33],
                prefix: "│  ".to_owned(),
            }],
            tails: false,
        });
        let select = |line, columns| {
            tui.set_sidebar_selection(Some(Selection { line, columns }));
        };

        // A screen 100 wide leaves the side panel's text 29 columns.
        select(1, 3..11);
        assert_eq!(
            side_panel(&tui, 100, 18),
            [
                "one",
                "├─ aaaaaaaa, bbbbbbbb,",
                "│  cccccccc, dddddddd",
                "two"
            ]
        );
        assert_eq!(selected(&tui, 100, 18), "aaaaaaaa");
        select(1, 23..31);
        assert_eq!(selected(&tui, 100, 18), "cccccccc");
        // The whole line, on both rows it is drawn on, without the space it
        // was broken at.
        select(1, 3..43);
        assert_eq!(
            selected(&tui, 100, 18),
            "aaaaaaaa, bbbbbbbb,cccccccc, dddddddd"
        );
        select(2, 0..3);
        assert_eq!(selected(&tui, 100, 18), "two");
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
                cut: 0..0,
                marked: Vec::new(),
                bold: Vec::new(),
                breaks: Vec::new(),
                tails: false,
            })
        );

        session.lock().unwrap().close();
        tui.invalidate(session.lock().unwrap().view_state());
        assert!(tui.shown.borrow().side_bar.is_none());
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
}
