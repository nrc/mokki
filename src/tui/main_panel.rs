use std::ops::Range;

use ratatui::Frame;
use ratatui::layout::{Constraint, Margin, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Row, Scrollbar, ScrollbarOrientation, ScrollbarState, Table, TableState,
};

use super::events::Focus;
use super::screen::{panel_block, panel_title};
use super::{Tui, WidthsKey, centred, styled_line};
use crate::data::display::{self, Data, DataKind};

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
/// `widths` is the widest cell in each column, of any number of tables under
/// the one row of headings, which is how the spans view and the grouped view
/// line up the tables they draw.
///
/// Every column asks for the widest thing in it, header included. When they do
/// not all fit, no column is cut to less than the widest one which does: the
/// same cap is put on all of them and lowered until the table fits, so the
/// columns which lose room are the ones with most of it.
///
/// A table too wide even then -- more columns than the panel has columns -- is
/// left to the renderer, which cuts it off at the right edge.
fn column_widths(headers: &[String], widths: &[usize], width: u16) -> impl Iterator<Item = u16> {
    // A column past the end of the header row has nowhere to be drawn, so its
    // width is not asked for either.
    let natural: Vec<u16> = headers
        .iter()
        .enumerate()
        .map(|(i, header)| {
            let cells = widths
                .get(i)
                .map_or(0, |&w| u16::try_from(w).unwrap_or(u16::MAX));
            text_width(header).max(cells)
        })
        .collect();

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

impl Tui {
    /// Draw whatever the session has rendered into the main panel.
    pub(super) fn draw_main(&self, frame: &mut Frame, area: Rect, content: &Data, layout: u64) {
        match &content.kind {
            DataKind::Table(table) if !table.rows.is_empty() => {
                let widths = self.laid_out((layout, false), || table.widths.clone());
                self.draw_table(
                    frame,
                    area,
                    &content.headers,
                    &widths,
                    &table_lines(table).collect::<Vec<_>>(),
                )
            }
            DataKind::Grouped(groups) if !groups.is_empty() => {
                let lines: Vec<TableLine> = groups
                    .iter()
                    .flat_map(|(description, table)| {
                        std::iter::once(TableLine::Heading(description.join(", ")))
                            .chain(table_lines(table))
                            .chain([TableLine::Blank])
                    })
                    .collect();
                let widths = self.laid_out((layout, false), || {
                    let mut widths: Vec<usize> = Vec::new();
                    for (_, table) in groups {
                        widths.resize(widths.len().max(table.widths.len()), 0);
                        for (width, &w) in widths.iter_mut().zip(&table.widths) {
                            *width = (*width).max(w);
                        }
                    }
                    widths
                });
                self.draw_table(frame, area, &content.headers, &widths, &lines)
            }
            DataKind::Tree(tree) if !tree.is_empty() => {
                self.draw_tree(frame, area, &content.headers, tree, layout)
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

    /// The widest cell in each column, as measured when the content was last
    /// laid out under `key`, or by `measure` if it has not been.
    ///
    /// Measured again only when what is shown changes, and not as more of
    /// the input arrives -- a wider row arriving would otherwise move every
    /// column after it under the user as they read. The fitting to the panel
    /// is done afresh on every frame, so a resized terminal still refits.
    fn laid_out(&self, key: WidthsKey, measure: impl FnOnce() -> Vec<usize>) -> Vec<usize> {
        let mut cached = self.widths.borrow_mut();
        match &*cached {
            Some((k, widths)) if *k == key => widths.clone(),
            _ => cached.insert((key, measure())).1.clone(),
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
    fn draw_table(
        &self,
        frame: &mut Frame,
        area: Rect,
        headers: &[String],
        widths: &[usize],
        lines: &[TableLine],
    ) {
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

        let widths = column_widths(headers, widths, inner.width).map(Constraint::Length);
        let header = Row::new(headers.iter().map(String::as_str)).bold();
        // A heading's row is left empty here and its text drawn over it
        // afterwards, so that it runs across the columns rather than being cut
        // to the first one. Only the rows on the screen are built.
        let shown = &lines[offset..(offset + page).min(total)];
        let rows = shown.iter().map(|line| match line {
            TableLine::Row(row, found) => Row::new(
                row.iter()
                    .enumerate()
                    .map(|(column, cell)| found_cell(cell, column, found)),
            ),
            _ => Row::default().height(1),
        });

        frame.render_widget(
            Table::new(rows, widths)
                .header(header)
                .column_spacing(COLUMN_GAP),
            inner,
        );
        for (y, line) in (inner.y + 1..inner.bottom()).zip(shown) {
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
    /// and the tree column to every span opened all the way, rather than to
    /// the rows on show, so that they hold still as the tree is walked.
    fn draw_tree(
        &self,
        frame: &mut Frame,
        area: Rect,
        headers: &[String],
        tree: &display::Tree,
        layout: u64,
    ) {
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

        // The tree column's width is kept in front of the others'.
        let rooted = self.span_nav.shows_root(tree);
        let widths = self.laid_out((layout, rooted), || {
            let tree_width = self.span_nav.widest(tree).max(tree.heading.chars().count());
            std::iter::once(tree_width)
                .chain(tree.widths.iter().copied())
                .collect()
        });
        let (&tree_width, widths) = widths.split_first().unwrap_or((&0, &[]));
        let tree_width = u16::try_from(tree_width).unwrap_or(u16::MAX);
        let rest = inner
            .width
            .saturating_sub(tree_width.saturating_add(COLUMN_GAP));
        let widths = std::iter::once(tree_width)
            .chain(column_widths(headers, widths, rest))
            .map(Constraint::Length);
        let header = Row::new(
            std::iter::once(tree.heading.as_str()).chain(headers.iter().map(String::as_str)),
        )
        .bold();
        // A line's cells are counted from the first column after the tree's,
        // as its table's search marks are. Only the rows on the screen are
        // built.
        let page = usize::from(visible).max(1);
        let rows = lines[offset..(offset + page).min(total)]
            .iter()
            .map(|line| {
                let found = line.found();
                let cell = match line.marked.is_empty() {
                    true => Text::raw(line.drawn(usize::from(tree_width))),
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

        let mut state = TableState::new().with_selected(selected.checked_sub(offset));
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

/// A cell of the main panel's table, with the search term in bold wherever
/// `found` says it is in this column.
///
/// Cut at its first line break, as a row a line tall would draw it anyway:
/// a break left in the middle of a line of spans is not a break at all, and
/// the text after it would be drawn on the end of the first line.
fn found_cell<'a>(cell: &'a str, column: usize, found: &[(usize, Range<usize>)]) -> Text<'a> {
    let cell = cell.lines().next().unwrap_or("");
    let bold: Vec<Range<usize>> = found
        .iter()
        .filter(|(at, _)| *at == column)
        .map(|(_, range)| range.clone())
        .collect();
    match bold.is_empty() {
        true => Text::raw(cell),
        false => styled_line(cell, None, &bold).into(),
    }
}
#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::style::Modifier;

    use super::*;
    use crate::data::model::Model;
    use crate::input::InputSource;
    use crate::session::{Session, State, View, ViewState};
    use crate::tui::test_utils::*;

    /// The scrollbar's thumb, as ratatui draws it: what the tests look for to
    /// tell a bar which is there from one which is not.
    const THUMB: &str = "\u{2588}";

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
            kind: DataKind::Table(Arc::new(display::Table::new(
                vec![
                    vec!["x".to_owned(), "ab and ab".to_owned()],
                    vec!["ab".to_owned(), "none".to_owned()],
                    vec!["x".to_owned(), "plain".to_owned()],
                ],
                vec![vec![(1, 0..2), (1, 7..9)], vec![(0, 0..2)], Vec::new()],
            ))),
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
            kind: DataKind::Table(Arc::new(display::Table::new(
                vec![vec!["ab\nafter".to_owned()]],
                vec![vec![(0, 0..2)]],
            ))),
        };
        show_content(&tui, &session, content);

        let screen = drawn(&tui, 60, 20);
        assert!(!screen.contains("after"), "{screen}");
        assert_eq!(bold_runs(&tui, 60, 20)[1], ["ab"]);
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
            format!("span ▲{}{gap}message{gap}n", blank("span ▲"))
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
    /// The widths `column_widths` gives a table written out as strings, in the
    /// width the panel has inside its border.
    fn widths(headers: &[&str], rows: &[&[&str]], width: u16) -> Vec<u16> {
        let data = table(headers, rows);
        let DataKind::Table(table) = &data.kind else {
            unreachable!("`table` builds a table")
        };
        column_widths(&data.headers, &table.widths, width).collect()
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
    fn rows_arriving_leave_the_columns_where_they_were() {
        // A wider row arriving as a watched file grows would otherwise move
        // every column after it under the user as they read; only a change to
        // what is shown measures them again.
        let tui = tui();
        let mut view_state = ViewState::default();
        let narrow = &[&["1", "x"][..]];
        let wide = &[&["1", "x"][..], &["12345", "y"]];
        let header = |tui: &Tui| main_panel(tui, 40, 20)[0].clone();

        view_state.set_content(table(&["a", "b"], narrow));
        tui.invalidate(&view_state);
        let before = header(&tui);
        view_state.set_reloaded_content(table(&["a", "b"], wide));
        tui.invalidate(&view_state);
        assert_eq!(header(&tui), before);

        view_state.set_content(table(&["a", "b"], wide));
        tui.invalidate(&view_state);
        assert_ne!(header(&tui), before);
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
                Arc::new(display::Table::new(
                    rows.iter().map(|r| vec![(*r).to_owned()]).collect(),
                    Vec::new(),
                )),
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
}
