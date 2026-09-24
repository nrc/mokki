use super::column_tree::{Axis, ColumnTree, complete_prefix, tree_of};
use crate::{
    UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind},
    },
    data::model::{Model, SPAN_SEPARATOR},
    input::InputSource,
    session::{Completion, Session, tree::TreeSidebar},
};

/// The line listed for the events outside every span.
const NO_SPAN: &str = "<no span>";

impl Command {
    pub const fn spans() -> Self {
        Command {
            name: "spans",
            aliases: &[],
            help: "Open the spans sidebar, listing the spans the events are in.

PREFIX: list only the spans whose path starts with this text. A span's path is the names of the spans it is inside and its own, joined by ` |> `, so it has to be quoted: `spans 'serve |> request'`.

The spans are drawn as a tree, each inside the span it was opened in, in alphabetical order; spans with the same path are one line. The events outside every span are listed first, as `<no span>`. Up and down move through the list, and left and right collapse and expand a span, one level at a time; a collapsed span is marked `▸`. enter or space adds the selected span to the filter, or takes it out again. A span is added as `span == 'path'`, or, with spans inside it, as `span >>> 'path'`, taking out the spans inside it; adding a span takes out the spans above it. `<no span>` is added as `!span`. The spans in the filter are ORed together, and ANDed with the rest of the filter. The ones already in it are shown in bold.
",
            signature: "spans [PREFIX]?",
            // Opening the side bar changes nothing to walk back to; a span
            // picked in it is a `filter` line, which is.
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: spans,
            complete_arg,
        }
    }
}

/// The span paths the argument could be finished as.
fn complete_arg(
    model: &Model,
    _input: &InputSource,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    complete_prefix(&model.span_paths(), index, arg)
}

/// The line for the events in no span, and every span path.
fn paths(model: &Model) -> Vec<String> {
    let mut paths = Vec::new();
    if model.has_unspanned() {
        paths.push(NO_SPAN.to_owned());
    }
    paths.extend(tree_of(&model.span_paths(), SPAN_SEPARATOR));
    paths
}

fn spans(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let prefix = match args.first() {
        None => None,
        Some(arg) => match &arg.kind {
            ParsedArgKind::Atom(a) => Some(a.text.clone()),
            _ => return Err(arg.error(format!("Unexpected argument: {arg}"))),
        },
    };
    if let Some(a) = args.get(1) {
        return Err(a.error(format!("Unexpected argument: {a}")));
    }

    session
        .view_state
        .show_sidebar(Box::new(TreeSidebar::new(ColumnTree::new(
            Axis {
                column: Column::Span,
                separator: SPAN_SEPARATOR,
                none: Some(NO_SPAN),
            },
            "spans",
            "Spans",
            "spans",
            paths,
            prefix,
        ))));
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{
        Error,
        cmd::{args::parse_args, cmds::exec_args},
        data::{
            display::{Cache, Data},
            json,
        },
        session::{Key, KeyPress, Selection, SidebarOverflow, View, ViewState},
    };

    /// A model whose spans start in an order other than their names':
    /// `startup` before `serve`. Two `serve |> request` spans differ by their
    /// fields, each with a span inside it; `request` is inside `startup` too,
    /// as a different span; and one event is in no span.
    fn model() -> Model {
        [
            (1, r#"[{"name":"serve"}]"#),
            (2, r#"[{"name":"serve"},{"name":"request","id":1}]"#),
            (3, r#"[{"name":"serve"},{"name":"request","id":2},{"name":"query"}]"#),
            (4, "null"),
            (0, r#"[{"name":"startup"}]"#),
            (6, r#"[{"name":"serve"},{"name":"request","id":1},{"name":"cache"}]"#),
            (7, r#"[{"name":"startup"},{"name":"request"}]"#),
        ]
        .iter()
        .map(|(second, spans)| {
            let line = format!(
                r#"{{"timestamp":"2026-08-24T07:04:0{second}Z","level":"INFO","fields":{{"message":"m"}},"spans":{spans}}}"#
            );
            serde_json::from_str::<json::Event>(&line).unwrap()
        })
        .collect()
    }

    /// A view which draws nothing but keeps the selection it is told about.
    #[derive(Default)]
    struct Blind(RefCell<Option<Selection>>);

    impl View for Blind {
        fn invalidate(&self, _state: &ViewState) {}

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn set_sidebar_selection(&self, selection: Option<Selection>) {
            *self.0.borrow_mut() = selection;
        }
    }

    /// A session over `model` with `line` run in it.
    fn opened_over(model: Model, line: &str) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model, None);
        let view = Blind::default();
        session.handle_input(line, &view);
        (session, view)
    }

    fn opened(line: &str) -> (Session, Blind) {
        opened_over(model(), line)
    }

    fn press(session: &mut Session, view: &Blind, key: Key) {
        let key = KeyPress {
            key,
            ctrl: false,
            shift: false,
        };
        session.press(key, view);
    }

    fn down(session: &mut Session, view: &Blind, times: usize) {
        for _ in 0..times {
            press(session, view, Key::Down);
        }
    }

    fn panel(session: &Session) -> String {
        session.view_state().side_bar.as_ref().unwrap().display()
    }

    fn marked(session: &Session) -> Vec<usize> {
        session.view_state().side_bar.as_ref().unwrap().marked()
    }

    fn filter(session: &Session) -> String {
        session
            .state
            .filter
            .as_ref()
            .map_or(String::new(), |p| p.to_string())
    }

    #[test]
    fn spans_opens_a_list_which_takes_the_keys() {
        let view = exec_args(&Command::spans(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert_eq!(sidebar.title(), "Spans");
        assert!(sidebar.takes_focus());
        assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
    }

    #[test]
    fn the_spans_are_drawn_as_a_tree_in_alphabetical_order() {
        // By name rather than by when they started, which puts `startup`
        // first. The two `serve |> request` spans are one line, with what is
        // inside either inside it.
        let (session, _) = opened("spans");
        assert_eq!(
            panel(&session),
            "\
<no span>
serve
└─ request
   ├─ cache
   └─ query
startup
└─ request"
        );
    }

    #[test]
    fn with_every_event_in_a_span_there_is_no_line_for_none() {
        let model: Model = [r#"{"level":"INFO","fields":{},"spans":[{"name":"a"}]}"#]
            .iter()
            .map(|line| serde_json::from_str::<json::Event>(line).unwrap())
            .collect();
        let (session, _) = opened_over(model, "spans");
        assert_eq!(panel(&session), "a");
    }

    #[test]
    fn an_argument_keeps_the_spans_whose_path_it_begins() {
        let (session, _) = opened("spans 'serve |> r'");
        assert_eq!(panel(&session), "serve |> request\n├─ cache\n└─ query");
        assert_eq!(
            session.view_state().side_bar.as_ref().unwrap().title(),
            "Spans `serve |> r`..."
        );
        // The line for no span goes with the rest.
        let (session, _) = opened("spans x");
        assert_eq!(panel(&session), "No spans starting with `x`.");
    }

    #[test]
    fn a_model_with_no_events_says_so_rather_than_showing_an_empty_panel() {
        let (mut session, view) = opened_over(Model::new(), "spans");
        assert_eq!(panel(&session), "No spans.");
        press(&mut session, &view, Key::Enter);
        assert_eq!(session.state.filter, None);
    }

    #[test]
    fn anything_but_one_atom_is_an_error() {
        assert!(exec_args(&Command::spans(), "a b").is_err());
        assert!(exec_args(&Command::spans(), "(a b)").is_err());
        assert!(exec_args(&Command::spans(), "a::b").is_err());
    }

    #[test]
    fn enter_toggles_a_span_or_no_span_in_the_filter() {
        let (mut session, view) = opened("spans");
        // `serve |> request |> query`.
        down(&mut session, &view, 4);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"span == "serve |> request |> query""#);
        assert_eq!(marked(&session), [4]);

        // `serve |> request` takes it out, since it takes in everything inside
        // it.
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"span >>> "serve |> request""#);
        assert_eq!(marked(&session), [2]);

        // No span is ORed on like any other, as the test for no span.
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"(span >>> "serve |> request") | (!span)"#
        );
        assert_eq!(marked(&session), [0, 2]);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"span >>> "serve |> request""#);

        // `startup |> request` is not inside `serve`, and stays apart from it.
        press(&mut session, &view, Key::Enter);
        down(&mut session, &view, 6);
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"((span >>> "serve |> request") | (!span)) | (span == "startup |> request")"#
        );
        assert_eq!(marked(&session), [0, 2, 6]);
    }

    #[test]
    fn a_filter_picked_from_the_list_keeps_the_events_it_names() {
        // `serve |> request`, whose three events are one in each of the two
        // spans at that path and one in a span inside them.
        let (mut session, view) = opened("spans");
        down(&mut session, &view, 2);
        press(&mut session, &view, Key::Enter);
        let Data::Table(table) = Cache::new().render(&session.model, &session.state) else {
            panic!("not a table");
        };
        assert_eq!(table.rows.len(), 3);
    }

    #[test]
    fn the_argument_is_completed_with_the_span_paths_it_begins() {
        let model = model();
        let offered = |typed: &str| {
            let args = parse_args(typed).unwrap();
            complete_arg(&model, &InputSource::None, 0, args.first())
        };
        let expected = |paths: &[&str]| {
            Completion::from(paths.iter().map(|p| p.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(
            offered("s"),
            expected(&[
                "serve ",
                "'serve |> request' ",
                "'serve |> request |> cache' ",
                "'serve |> request |> query' ",
                "startup ",
                "'startup |> request' ",
            ])
        );
        assert_eq!(
            offered("'serve |> request |> q'"),
            expected(&["'serve |> request |> query' "])
        );
        // The line for no span is not a span to name.
        assert_eq!(offered("'<'"), Completion::None);
    }
}
