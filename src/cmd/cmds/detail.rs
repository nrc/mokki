use std::{
    mem::{replace, take},
    ops::Range,
};

use crate::{
    UserError,
    cmd::{
        Column, Command, FIELD_CALL, Shorthand,
        args::{ParsedArg, shown},
        cmds::{
            NO_MESSAGE, NOTHING_SELECTED, column_tree, navigate::SPANS, no_args, no_args_complete,
        },
        filter_line,
        predicate::Predicate,
    },
    data::{
        detail::{Detail, Value},
        model::{Model, SPAN_SEPARATOR, SpanId},
    },
    session::{
        CurrentSelection, History, Key, Scroll, Selection, Session, SidebarController,
        SidebarOverflow, State, View,
    },
};

impl Command {
    pub const fn detail() -> Self {
        Command {
            name: "detail",
            aliases: &[],
            help: "Show all fields of selected span or event.

Shortcut: `d`.

Within the detail panel, use `up` and `down` to move through the list. On a field, use `space`/`enter` to add or remove its value to the main filter, and `+` (or `=`)/`-` to show or hide it as a column. On an event or span in the span tree, use `space`/`enter` to select it in the main panel, and `d` to show its detail.
",
            signature: "detail",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: detail,
            complete_arg: no_args_complete,
        }
    }
}

fn detail(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    no_args(&args)?;
    session
        .view_state
        .show_sidebar(Box::new(DetailSidebar::default()));
    Ok(())
}

/// The side bar `detail` opens, which follows the main panel's selection
/// until `enter` in it moves that.
#[derive(Default)]
struct DetailSidebar {
    /// What the main panel has selected.
    current: Option<CurrentSelection>,
    /// What is listed: `current`, unless that was picked from this list, which
    /// stays to pick from again, or the main panel cannot show what is listed.
    item: Option<CurrentSelection>,
    /// The span `item` is directly in.
    parent: Option<SpanId>,
    /// Whether the main panel has been asked to select something, which is not
    /// to be followed.
    picking: bool,
    lines: Vec<String>,
    /// The id of the span listed, in its path, and the names of the fields.
    bold: Vec<(usize, Range<usize>)>,
    entries: Vec<Entry>,
    /// The lines of the tree.
    tree: Range<usize>,
    /// Which of `entries` the keys are on.
    at: usize,
    /// The lines whose values are in the filter on the screen.
    marked: Vec<usize>,
}

/// The column the values start at, unless what is in front of one is wider,
/// and where all of them carry on from when they are wrapped.
const VALUE_COLUMN: usize = 16;

/// Something in the side bar the keys can be on.
#[derive(Debug)]
struct Entry {
    kind: Kind,
    line: usize,
    /// What of the line the selection covers.
    columns: Range<usize>,
}

#[derive(Debug, Clone, PartialEq)]
enum Kind {
    /// A column, and the comparison which asks for its value; see
    /// [`Value::test`].
    Column(Column, Option<Predicate>),
    Inside(CurrentSelection),
}

impl DetailSidebar {
    fn push(&mut self, kind: Kind, before: &str, name: &str, after: &str) {
        let start = before.chars().count();
        self.entries.push(Entry {
            kind,
            line: self.lines.len(),
            columns: start..start + name.chars().count(),
        });
        self.lines.push(format!("{before}{name}{after}"));
    }

    /// The path of a span, as the ids in it, with its own in bold.
    fn push_path(&mut self, path: &[String]) {
        let ids: Vec<String> = path.iter().map(|id| shown(id)).collect();
        let Some(id) = ids.last() else {
            return;
        };
        let line = ids.join(SPAN_SEPARATOR);
        let end = line.chars().count();
        self.bold
            .push((self.lines.len(), end - id.chars().count()..end));
        self.lines.push(line);
        self.push_gap();
    }

    fn push_value(&mut self, value: Value) {
        let name = value.column.to_string();
        if let Column::Field(_) = value.column {
            // What is between the brackets of `field(...)`.
            let columns = FIELD_CALL.len() + 1..name.chars().count() - 1;
            self.bold.push((self.lines.len(), columns));
        }
        let pad = VALUE_COLUMN.saturating_sub(name.chars().count() + 1).max(1);
        let after = format!(":{:pad$}{}", "", shown(&value.text));
        self.push(Kind::Column(value.column, value.test), "", &name, &after);
    }

    /// A blank line, to set the path, the columns, the tree and the fields
    /// apart.
    fn push_gap(&mut self) {
        if !self.lines.is_empty() {
            self.lines.push(String::new());
        }
    }

    /// List `item` afresh.
    fn list(&mut self, model: &Model) {
        self.lines.clear();
        self.bold.clear();
        self.entries.clear();
        self.tree = 0..0;
        self.parent = None;
        let Some(detail) = self.item.and_then(|item| Detail::new(model, item)) else {
            return;
        };
        self.parent = detail.parent;
        self.push_path(&detail.path);
        for value in detail.columns {
            self.push_value(value);
        }
        if !detail.inside.is_empty() {
            self.push_gap();
            let start = self.lines.len();
            for inside in detail.inside {
                let text = inside.text.map_or(NO_MESSAGE.to_owned(), |t| shown(&t));
                self.push(Kind::Inside(inside.item), &inside.tree, &text, "");
            }
            self.tree = start..self.lines.len();
        }
        if !detail.fields.is_empty() {
            self.push_gap();
            for value in detail.fields {
                self.push_value(value);
            }
        }
    }

    fn select(&mut self, at: usize, view: &dyn View) {
        self.at = at;
        view.set_sidebar_selection(self.entries.get(at).map(|entry| Selection {
            line: entry.line,
            columns: entry.columns.clone(),
        }));
    }
}

/// `predicate` as it is typed, if it asks for a value of the column `test`
/// does in the same way: two such are ORed in the filter, and two of different
/// columns ANDed.
fn value_of(predicate: &Predicate, test: &Predicate) -> Option<String> {
    match (predicate, test) {
        (Predicate::Binary(column, op, _), Predicate::Binary(test_column, test_op, _))
            if column == test_column && op == test_op =>
        {
            Some(predicate.to_string())
        }
        _ => None,
    }
}

/// Whether `filter` has the value `test` asks for, or for the span, which has
/// none, the one at `path`.
fn is_filtered(filter: &Predicate, test: Option<&Predicate>, path: Option<&str>) -> bool {
    match (test, path) {
        (Some(test), _) => filter
            .values(&|p| value_of(p, test))
            .contains(&test.to_string()),
        (None, Some(path)) => column_tree::filtered(filter, &SPANS)
            .iter()
            .any(|p| p == path),
        (None, None) => false,
    }
}

impl SidebarController for DetailSidebar {
    fn command(&self) -> &'static str {
        "detail"
    }

    fn title(&self) -> String {
        match self.item {
            None => "Detail",
            Some(CurrentSelection::Event(_)) => "Event detail",
            Some(CurrentSelection::Span(_)) => "Span detail",
        }
        .to_owned()
    }

    fn display(&self) -> String {
        match self.lines.is_empty() {
            true => NOTHING_SELECTED.to_owned(),
            false => self.lines.join("\n"),
        }
    }

    fn refresh(
        &mut self,
        model: &Model,
        _history: &History,
        _newest: &State,
        shown: &State,
        view: &dyn View,
    ) {
        let was = self.entries.get(self.at).map(|entry| entry.kind.clone());
        self.list(model);
        let path = self.item.and_then(|item| model.span_path_of(item));
        self.marked = self
            .entries
            .iter()
            .filter(|entry| match (&entry.kind, &shown.filter) {
                (Kind::Column(_, test), Some(filter)) => is_filtered(filter, test.as_ref(), path),
                _ => false,
            })
            .map(|entry| entry.line)
            .collect();
        // On what it was on, or as near as the list now reaches.
        let at = was
            .and_then(|was| self.entries.iter().position(|entry| entry.kind == was))
            .unwrap_or(self.at.min(self.entries.len().saturating_sub(1)));
        self.select(at, view);
    }

    fn set_current(&mut self, current: Option<CurrentSelection>) -> bool {
        let picked = take(&mut self.picking);
        let moved = replace(&mut self.current, current) != current;
        if picked || !moved {
            return false;
        }
        self.item = current;
        true
    }

    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Wrap {
            indent: VALUE_COLUMN,
        }
    }

    fn cut(&self) -> Range<usize> {
        self.tree.clone()
    }

    fn takes_focus(&self) -> bool {
        true
    }

    fn marked(&self) -> Vec<usize> {
        self.marked.clone()
    }

    fn bold(&self) -> Vec<(usize, Range<usize>)> {
        self.bold.clone()
    }

    fn on_press(&mut self, key: Key, session: &mut Session, view: &dyn View) {
        if let Some(by) = Scroll::from_key(key) {
            let page = view.sidebar_height();
            let to = by.step(self.at, self.entries.len(), |i| self.entries[i].line, page);
            return self.select(to, view);
        }
        let Some(entry) = self.entries.get(self.at) else {
            return;
        };
        // Changes to the filter and the columns are run as lines, so that they
        // are frames in the history like any other, and saved.
        match (key, &entry.kind) {
            (Key::Enter | Key::Char(' '), Kind::Column(_, test)) => {
                let filter = session.state.filter.clone();
                let model = &session.model;
                let filter = match test {
                    Some(test) => {
                        let value = (test.to_string(), test.clone());
                        Predicate::toggle(filter, &|p| value_of(p, test), &[value], &|_| false)
                    }
                    // As `navigate spans` does: a span with others inside it
                    // takes them in, but the span an event is in is only that.
                    None => {
                        let Some(path) = self.item.and_then(|item| model.span_path_of(item)) else {
                            return;
                        };
                        let parent = self.entries.iter().any(|entry| {
                            matches!(entry.kind, Kind::Inside(CurrentSelection::Span(_)))
                        });
                        column_tree::toggle(filter, &SPANS, model, path, parent)
                    }
                };
                session.handle_input(&filter_line(filter), view);
            }
            (Key::Enter | Key::Char(' '), Kind::Inside(item)) => {
                self.picking = true;
                view.select_in_main(*item);
            }
            // `=` is `+` without the shift.
            (Key::Char(sign @ ('+' | '=' | '-')), Kind::Column(column, _)) => {
                let sign = if sign == '-' { '-' } else { '+' };
                session.handle_input(&format!("columns {sign}{column}"), view);
            }
            (Key::Char('d'), kind) => {
                let item = match kind {
                    Kind::Inside(item) => Some(*item),
                    Kind::Column(Column::Span, _) => self.parent.map(CurrentSelection::Span),
                    Kind::Column(..) => None,
                };
                if let Some(item) = item {
                    self.picking = true;
                    view.select_in_main(item);
                    self.item = Some(item);
                    // From the top of the new list.
                    self.entries.clear();
                    self.at = 0;
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data::model::EventId, input::InputSource, session::Blind};

    /// `outer` holds `first` and then `inner`, which holds `second` and an
    /// event with no message; `third` is in no span.
    fn model() -> Model {
        Model::from_lines([
            r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"INFO","fields":{"message":"first\nline","x":1,"path":""},"target":"app","spans":[{"name":"outer","id":7}]}"#,
            r#"{"timestamp":"2026-08-24T07:04:38.000002Z","level":"WARN","fields":{"message":"second"},"spans":[{"name":"outer","id":7},{"name":"inner"}]}"#,
            r#"{"timestamp":"2026-08-24T07:04:38.000003Z","level":"INFO","fields":{"message":3},"spans":[{"name":"outer","id":7},{"name":"inner"}]}"#,
            r#"{"level":"INFO","fields":{"message":"third"}}"#,
        ])
    }

    fn event(i: usize) -> Option<CurrentSelection> {
        Some(CurrentSelection::Event(EventId::from_index(i)))
    }

    fn span(i: usize) -> Option<CurrentSelection> {
        Some(CurrentSelection::Span(SpanId::from_index(i)))
    }

    /// A session showing the detail of `item`.
    fn opened(item: Option<CurrentSelection>) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model(), None);
        let view = Blind::default();
        session.handle_input("detail", &view);
        session.set_sidebar_current(item, &view);
        (session, view)
    }

    /// Move down to the line starting with `start`, tree aside, and press
    /// `key` there.
    fn press_on(session: &mut Session, view: &Blind, start: &str, key: Key) {
        session.press(Key::Home, view);
        let text = session.sidebar_text();
        let lines: Vec<&str> = text.lines().collect();
        let on = |view: &Blind| {
            let selection = view.0.borrow().clone().expect("a selection");
            let line = lines[selection.line].chars().skip(selection.columns.start);
            line.collect::<String>().starts_with(start)
        };
        for _ in 0..lines.len() {
            if on(view) {
                return session.press(key, view);
            }
            session.press(Key::Down, view);
        }
        panic!("no line starts with {start}: {text}");
    }

    const OUTER: &str = "\
outer

date:           2026-08-24
time:           07:04:38.000001-000003
span:           outer

├─ first\\nline
└─ inner
   ├─ second
   └─ <no message>

field(id):      7";

    #[test]
    fn an_event_s_columns_are_listed_and_then_its_fields() {
        // The message is not listed twice, a column with nothing in it not at
        // all, and a field with nothing in it as it is.
        let (session, _) = opened(event(0));
        assert_eq!(
            session.sidebar_text(),
            "\
message:        first\\nline
date:           2026-08-24
time:           07:04:38.000001
span:           outer
level:          info
target:         app

field(path):    
field(x):       1"
        );
        // A message which is no string is in no column, so is kept as a field.
        let (session, _) = opened(event(2));
        assert!(
            session
                .sidebar_text()
                .ends_with("level:          info\n\nfield(message): 3")
        );
    }

    #[test]
    fn a_span_lists_what_is_inside_it_between_its_columns_and_its_fields() {
        let (session, _) = opened(span(0));
        assert_eq!(session.sidebar_text(), OUTER);
        let side_bar = session.view_state().side_bar.as_ref().unwrap();
        assert_eq!(side_bar.cut(), 6..10);
    }

    /// The parts of the side bar's text in bold.
    fn bold(session: &Session) -> Vec<String> {
        let text = session.sidebar_text();
        let lines: Vec<&str> = text.lines().collect();
        let side_bar = session.view_state().side_bar.as_ref().unwrap();
        let bold = side_bar.bold().into_iter();
        bold.map(|(line, columns)| {
            let line = lines[line].chars().skip(columns.start);
            line.take(columns.len()).collect()
        })
        .collect()
    }

    #[test]
    fn a_span_s_path_is_above_its_columns_with_its_own_id_in_bold() {
        // Numbered only where another span's name starts the same.
        let model = Model::from_lines([
            r#"{"fields":{},"spans":[{"name":"foo"},{"name":"connection_a"}]}"#,
            r#"{"fields":{},"spans":[{"name":"foo"},{"name":"connection_b"},{"name":"bar"}]}"#,
        ]);
        let mut session = Session::new(InputSource::None, model, None);
        let view = Blind::default();
        session.handle_input("detail", &view);
        for (item, path, id) in [
            (span(0), "foo\n\n", "foo"),
            (span(2), "foo |> connecti.1\n\n", "connecti.1"),
            (span(3), "foo |> connecti.1 |> bar\n\n", "bar"),
        ] {
            session.set_sidebar_current(item, &view);
            let text = session.sidebar_text();
            assert!(text.starts_with(path), "{text}");
            assert_eq!(bold(&session), [id]);
        }
    }

    #[test]
    fn the_names_of_fields_are_in_bold() {
        let (session, _) = opened(span(0));
        assert_eq!(bold(&session), ["outer", "id"]);
        let (session, _) = opened(event(0));
        assert_eq!(bold(&session), ["path", "x"]);
    }

    #[test]
    fn nothing_selected_or_an_id_the_model_no_longer_has_says_so() {
        for item in [None, event(9), span(9)] {
            let (session, _) = opened(item);
            assert_eq!(session.sidebar_text(), NOTHING_SELECTED);
        }
    }

    #[test]
    fn columns_and_fields_are_toggled_in_the_filter_and_the_columns() {
        let (mut session, view) = opened(event(0));
        press_on(&mut session, &view, "level", Key::Enter);
        press_on(&mut session, &view, "field(x)", Key::Char(' '));
        assert_eq!(
            session.state.filter_text(),
            r#"(level == "info") & (field(x) == 1)"#
        );
        let side_bar = session.view_state().side_bar.as_ref().unwrap();
        assert_eq!(side_bar.marked(), [4, 8]);
        press_on(&mut session, &view, "level", Key::Enter);
        assert_eq!(session.state.filter_text(), "field(x) == 1");

        let x = Column::Field("x".to_owned());
        press_on(&mut session, &view, "field(x)", Key::Char('='));
        assert!(session.state.columns.contains(&x));
        press_on(&mut session, &view, "field(x)", Key::Char('-'));
        assert!(!session.state.columns.contains(&x));
        press_on(&mut session, &view, "target", Key::Char('-'));
        assert!(!session.state.columns.contains(&Column::Target));
    }

    #[test]
    fn plus_and_minus_do_nothing_in_the_tree() {
        let (mut session, view) = opened(span(0));
        let before = session.state.clone();
        for key in ['+', '-'] {
            press_on(&mut session, &view, "inner", Key::Char(key));
        }
        assert_eq!(session.state, before);
        assert_eq!(session.sidebar_text(), OUTER);
    }

    #[test]
    fn d_goes_into_the_tree_and_out_by_the_span_column() {
        let (mut session, view) = opened(span(0));
        press_on(&mut session, &view, "second", Key::Char('d'));
        assert!(session.sidebar_text().contains("message:        second"));
        assert_eq!(view.0.borrow().as_ref().unwrap().line, 0);
        // To the span the event is in, and then to that one's parent, which
        // has none of its own to go to.
        press_on(&mut session, &view, "span", Key::Char('d'));
        assert!(session.sidebar_text().contains("span:           inner"));
        for _ in 0..2 {
            press_on(&mut session, &view, "span", Key::Char('d'));
            assert_eq!(session.sidebar_text(), OUTER);
        }
        // `d` has no meaning on any other column.
        press_on(&mut session, &view, "date", Key::Char('d'));
        assert_eq!(session.sidebar_text(), OUTER);
    }

    #[test]
    fn what_d_shows_stays_until_the_main_panel_s_selection_moves() {
        let (mut session, view) = opened(span(0));
        press_on(&mut session, &view, "second", Key::Char('d'));
        // Nothing, since the main panel could not show the event.
        assert!(!session.set_sidebar_current(None, &view));
        assert!(session.sidebar_text().contains("second"));
        assert!(session.set_sidebar_current(event(3), &view));
        assert!(session.sidebar_text().contains("third"));
    }

    #[test]
    fn a_name_too_long_for_the_column_is_followed_by_one_space() {
        let line = r#"{"fields":{"eight_ch":1,"nine_char":2,"a b":3,"much_too_long":4}}"#;
        let mut session = Session::new(InputSource::None, Model::from_lines([line]), None);
        let view = Blind::default();
        session.handle_input("detail", &view);
        session.set_sidebar_current(event(0), &view);
        assert_eq!(
            session.sidebar_text(),
            "\
field('a b'):   3
field(eight_ch): 1
field(much_too_long): 4
field(nine_char): 2"
        );
    }

    #[test]
    fn values_of_one_column_are_ored() {
        let (mut session, view) = opened(event(0));
        press_on(&mut session, &view, "level", Key::Enter);
        session.set_sidebar_current(event(1), &view);
        press_on(&mut session, &view, "level", Key::Enter);
        assert_eq!(
            session.state.filter_text(),
            r#"(level == "info") | (level == "warn")"#
        );
    }

    #[test]
    fn a_span_is_filtered_by_its_path_as_navigate_does() {
        // With everything inside it for a span, but not for an event in it.
        for (item, filter) in [
            (span(0), r#"span >>> "outer.0""#),
            (span(1), r#"span == "outer.0 |> inner.0""#),
            (event(0), r#"span == "outer.0""#),
        ] {
            let (mut session, view) = opened(item);
            press_on(&mut session, &view, "span", Key::Enter);
            assert_eq!(session.state.filter_text(), filter);
            assert_eq!(
                session
                    .view_state()
                    .side_bar
                    .as_ref()
                    .unwrap()
                    .marked()
                    .len(),
                1
            );
            press_on(&mut session, &view, "span", Key::Enter);
            assert_eq!(session.state.filter_text(), "");
        }
    }

    #[test]
    fn the_filter_of_every_value_keeps_the_event_it_is_from_and_is_taken_out_again() {
        // A time past the microsecond, which is all of it that is drawn, and
        // values which are awkward to write as a literal.
        let lines = [
            r#"{"timestamp":"2026-08-24T07:04:38.123456789Z","level":"INFO","fields":{"message":"it's \"a\"\n\\","f":-1.5,"n":null,"o":{"k":[1]},"b":true,"e":"","big":18446744073709551615,"s":"3"},"target":"app::db","filename":"src/a.rs","line_number":3,"threadName":"main","threadId":"ThreadId(1)","spans":[{"name":"s"}]}"#,
            r#"{"timestamp":"2026-08-25T07:04:38Z","level":"WARN","fields":{"message":"other"},"threadId":"ThreadId(2)","spans":[{"name":"s"}]}"#,
        ];
        for item in [event(0), event(1), span(0)] {
            let mut session = Session::new(InputSource::None, Model::from_lines(lines), None);
            let view = Blind::default();
            session.handle_input("view events", &view);
            session.handle_input("detail", &view);
            session.set_sidebar_current(item, &view);
            let names: Vec<String> = session
                .sidebar_text()
                .lines()
                .filter_map(|l| Some(l.split_once(':')?.0.to_owned()))
                .collect();
            for name in names {
                press_on(&mut session, &view, &format!("{name}:"), Key::Enter);
                let filter = session.state.filter_text();
                assert!(!filter.is_empty(), "{name}");
                assert!(!session.view_state().content.is_empty_table(), "{filter}");
                let marked = session.view_state().side_bar.as_ref().unwrap().marked();
                assert_eq!(marked.len(), 1, "{filter}");
                press_on(&mut session, &view, &format!("{name}:"), Key::Enter);
                assert_eq!(session.state.filter_text(), "");
            }
        }
    }
}
