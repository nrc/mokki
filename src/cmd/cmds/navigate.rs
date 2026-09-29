use super::column_tree::{self, Axis, Names, NoneLine, read_string, string_literal};
use crate::{
    UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind},
        predicate::Atom,
    },
    data::{
        filter::span_path,
        model::{Model, SPAN_SEPARATOR},
    },
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn navigate() -> Self {
        Command {
            name: "navigate",
            aliases: &[],
            help: "Open a sidebar listing the spans, the source files, the targets or the threads of the events.

spans: the spans the events are in. Each span has an id: the first 8 characters of its name and a number, counted from 0 among the spans whose names start with the same 8, in the order they were first seen -- `request.0`, `request.1`. Where no other span's name starts the same, the id is drawn without its `.0`, as the start of the name in bold; otherwise it is drawn in bold in brackets after the name. A span's path is the ids of the spans it is inside and its own, joined by ` |> `, so it has to be quoted: `navigate spans 'serve.0 |> request.1'`. An id typed without a number is the one numbered 0: `'serve |> request'` is `serve.0 |> request.0`. PREFIX lists only the spans whose path starts with it. Each span is drawn inside the span it was opened in, in alphabetical order of id. The events outside every span are listed first, as `<no span>`, which is added to the filter as `!span`.

dirs, or fs: the source files of the events, drawn as a tree of directories. PREFIX lists only the files which start with it. A path with a `/` in it has to be quoted: `navigate dirs 'src/data'`.

targets: the targets of the events, drawn as a tree of modules. PREFIX lists only the targets which start with it. A module path needs no quotes: `navigate targets app::db`.

threads: the threads of the events, as a list rather than a tree, in the order of their ids. A thread is listed by its name, or by its id where it has none; threads with the same name are one line. PREFIX lists only the threads which start with it. The events on no thread are listed first, as `<no thread>`, which is added to the filter as `!thread`.

Each of these may be shortened to any prefix of it which is not the start of another, but not quoted: `t` could be `targets` or `threads`. In a tree, every level above a value is listed too. Up and down move through the list, and left and right collapse and expand a level, one at a time; a collapsed level is marked `▸`. enter or space adds the selected value to the filter, or takes it out again. A value with others inside it is added as `span >>> 'name'` (or `filename`, or `target`), taking out the ones inside it; adding a value takes out the levels above it. The values in the filter are ORed together, and ANDed with the rest of the filter. The ones already in it are shown in bold.
",
            signature: "navigate spans|dirs|fs|targets|threads [PREFIX]?",
            // Opening the side bar changes nothing to walk back to; a value
            // picked in it is a `filter` line, which is.
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: navigate,
            complete_arg,
        }
    }
}

/// The spans, by path, with a line for the events outside every span.
pub(super) static SPANS: Axis = Axis {
    column: Column::Span,
    separator: Some(SPAN_SEPARATOR),
    none: Some(NoneLine {
        line: "<no span>",
        any: Model::has_unspanned,
    }),
    values: Model::span_paths,
    names: Some(span_names),
    literal: string_literal,
    read: read_span,
    paths: false,
    title: "Spans",
    noun: "spans",
};

/// A span's path in a filter, as the path it names: `'a |> b'` is the
/// `a.0 |> b.0` listed, so it is in bold and picking that line takes it out.
fn read_span(atom: &Atom) -> Option<String> {
    read_string(atom).map(|path| span_path(&path))
}

fn span_names(model: &Model) -> Names {
    model
        .span_names()
        .map(|(path, name, id)| (path.to_owned(), (name.to_owned(), id.to_owned())))
        .collect()
}

/// The source files, as paths of directories.
pub(super) static FILES: Axis = Axis {
    column: Column::Filename,
    separator: Some("/"),
    none: None,
    values: Model::filenames,
    names: None,
    literal: string_literal,
    read: read_string,
    paths: false,
    title: "Files",
    noun: "files",
};

/// The targets, as modules: a target is typed as the path it is.
pub(super) static TARGETS: Axis = Axis {
    column: Column::Target,
    separator: Some("::"),
    none: None,
    values: targets_of,
    names: None,
    literal: string_literal,
    read: read_string,
    paths: true,
    title: "Targets",
    noun: "targets",
};

fn targets_of(model: &Model) -> Vec<String> {
    model.targets().to_vec()
}

/// The threads, as a flat list: a thread is inside no other.
///
/// Filtered by name, which takes in every thread of that name, or by id for a
/// thread with no name. `thread` compares a number with the id and text with
/// the name, so the id has to be a number in the filter to ask for it.
pub(super) static THREADS: Axis = Axis {
    column: Column::Thread,
    separator: None,
    none: Some(NoneLine {
        line: "<no thread>",
        any: Model::has_threadless,
    }),
    values: Model::thread_labels,
    names: None,
    literal: thread_literal,
    read: read_thread,
    paths: false,
    title: "Threads",
    noun: "threads",
};

/// A thread's line as the literal which asks for it: the id of a thread with
/// no name is a number, and the rest are names.
///
/// A thread named `7` beside one numbered 7 with no name is one line, which
/// asks for the numbered one: the two are drawn the same in the table too.
fn thread_literal(model: &Model, label: &str) -> Atom {
    match label.parse::<u64>() {
        Ok(id) if model.is_unnamed_thread(label) => Atom::Number(id as f64),
        _ => Atom::String(label.to_owned()),
    }
}

/// The line a literal asks for: a name, or an id, which is a whole number.
fn read_thread(atom: &Atom) -> Option<String> {
    match atom {
        Atom::String(s) => Some(s.clone()),
        Atom::Number(n) if n.fract() == 0.0 && *n >= 0.0 => Some((*n as u64).to_string()),
        _ => None,
    }
}

/// The words the first argument can be, and the tree each one opens, in the
/// order they are offered. `targets` and `threads` share a first letter, so a
/// prefix of either may be the start of both; see [`axes_of`].
const TREES: [(&str, &Axis); 5] = [
    ("spans", &SPANS),
    ("dirs", &FILES),
    ("fs", &FILES),
    ("targets", &TARGETS),
    ("threads", &THREADS),
];

/// The words in [`TREES`], for an error to list.
fn tree_words() -> Vec<String> {
    TREES.iter().map(|(w, _)| (*w).to_owned()).collect()
}

/// The words of [`TREES`] the first argument is an unquoted prefix of, with
/// the tree each names. Quoted, it is text rather than a word, and starts
/// none of them.
fn axes_of(arg: &ParsedArg) -> Vec<(&'static str, &'static Axis)> {
    let ParsedArgKind::Atom(a) = &arg.kind else {
        return Vec::new();
    };
    if a.quoted || a.text.is_empty() {
        return Vec::new();
    }
    TREES
        .iter()
        .filter(|(word, _)| word.starts_with(a.text.as_str()))
        .copied()
        .collect()
}

/// The tree the first argument names, if it names one alone.
fn axis_of(arg: &ParsedArg) -> Option<&'static Axis> {
    match axes_of(arg).as_slice() {
        [(_, axis)] => Some(axis),
        _ => None,
    }
}

/// The first argument is finished as one of the words in [`TREES`], and the
/// one after it as a value of the tree the first names.
fn complete_arg(
    model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let Some(first) = before.first() else {
        let typed = match arg.map(|a| &a.kind) {
            None => "",
            Some(ParsedArgKind::Atom(a)) if !a.quoted => a.text.as_str(),
            Some(_) => return Completion::None,
        };
        return TREES
            .iter()
            .filter(|(word, _)| word.starts_with(typed))
            .map(|(word, _)| format!("{word} "))
            .collect::<Vec<_>>()
            .into();
    };
    match axis_of(first) {
        Some(axis) => column_tree::complete(model, axis, index - 1, arg),
        None => Completion::None,
    }
}

/// The error for a first argument which is the start of more than one word,
/// pointing at it.
fn ambiguous(arg: &ParsedArg, words: &[(&str, &Axis)]) -> UserError {
    let typed = match &arg.kind {
        ParsedArgKind::Atom(a) => a.text.as_str(),
        _ => "",
    };
    let words = words.iter().map(|(w, _)| (*w).to_owned()).collect();
    match arg.error(format!("`{typed}` is ambiguous")) {
        error @ UserError::Other(_) => error,
        error => error.suggesting("could be any of", words),
    }
}

fn navigate(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let Some((first, rest)) = args.split_first() else {
        return Err(UserError::Other(
            "Expected what to navigate: `spans`, `dirs`, `targets` or `threads`".to_owned(),
        ));
    };
    let axes = axes_of(first);
    if axes.len() > 1 {
        return Err(ambiguous(first, &axes));
    }
    let axis = axis_of(first).ok_or_else(|| {
        match first.error(format!(
            "Expected `spans`, `dirs`, `targets` or `threads`: found {first}"
        )) {
            // An argument with no span in the line has nowhere to draw the
            // suggestions under.
            error @ UserError::Other(_) => error,
            error => error.suggesting("expected one of", tree_words()),
        }
    })?;
    column_tree::open(session, rest, axis)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{
            args::parse_args,
            cmds::{exec, exec_args, session, typed, typed_target},
        },
        session::{Blind, Key, Selection, SidebarOverflow},
    };

    /// A session over `model` with `line` run in it.
    fn opened_over(model: Model, line: &str) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model, None);
        let view = Blind::default();
        session.handle_input(line, &view);
        (session, view)
    }

    fn down(session: &mut Session, view: &Blind, times: usize) {
        for _ in 0..times {
            session.press_key(Key::Down, view);
        }
    }

    /// The lines drawn marked, by their number.
    fn marked_lines(session: &Session) -> Vec<usize> {
        session.view_state().side_bar.as_ref().unwrap().marked()
    }

    /// What is offered for the argument after `tree`, typed as `arg`, or with
    /// nothing typed of it for `None`.
    fn offered(model: &Model, tree: &str, arg: Option<&str>) -> Completion {
        let before = parse_args(tree).unwrap();
        let arg = arg.map(|a| parse_args(a).unwrap().remove(0));
        complete_arg(model, &InputSource::None, &before, 1, arg.as_ref())
    }

    /// The completions given as the strings they are.
    fn expected(values: &[&str]) -> Completion {
        Completion::from(values.iter().map(|v| v.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn each_word_opens_its_own_tree_under_its_own_title() {
        // The titles are the trees', and not the command's.
        for (line, title) in [
            ("spans", "Spans"),
            ("dirs", "Files"),
            ("fs", "Files"),
            ("targets", "Targets"),
            ("threads", "Threads"),
            // A prefix of a word is that word.
            ("s", "Spans"),
            ("d", "Files"),
            ("f", "Files"),
            ("tar", "Targets"),
            ("th", "Threads"),
        ] {
            let view = exec_args(&Command::navigate(), line).unwrap().view_state;
            let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
            assert_eq!(sidebar.title(), title, "{line}");
            assert!(sidebar.takes_focus());
            assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
            assert_eq!(sidebar.command(), "navigate");
        }
    }

    #[test]
    fn a_tree_has_to_be_named_and_named_as_a_bare_word() {
        let Err(error) = exec_args(&Command::navigate(), "") else {
            panic!("`navigate` needs to be told what to list");
        };
        assert_eq!(
            error.message(),
            "Expected what to navigate: `spans`, `dirs`, `targets` or `threads`"
        );
        // Quoted, it is text rather than the word, as `fields`'s `by` is.
        for line in ["x", "'spans'", "spansx"] {
            let Err(UserError::InputError(e)) = exec_args(&Command::navigate(), line) else {
                panic!("`{line}` names no tree");
            };
            assert!(e.message.starts_with("Expected `spans`"), "{line}");
            assert_eq!(
                e.suggestion_line().unwrap(),
                "- expected one of: spans, dirs, fs, targets, threads"
            );
        }
        // A group has no span of its own to point at, so no suggestions
        // either -- but is still an error, and not a panic.
        let Err(error) = exec_args(&Command::navigate(), "(spans)") else {
            panic!("a group names no tree");
        };
        assert!(error.message().starts_with("Expected `spans`"));
    }

    #[test]
    fn a_prefix_of_both_targets_and_threads_is_ambiguous() {
        // Rather than whichever is listed first: `t` read as `targets` would
        // open a panel the user may not have meant, with no word of warning.
        let Err(UserError::InputError(e)) = exec_args(&Command::navigate(), "t") else {
            panic!("`t` is the start of two trees");
        };
        assert_eq!(e.message, "`t` is ambiguous");
        assert_eq!(
            e.suggestion_line().unwrap(),
            "- could be any of: targets, threads"
        );
        // And there is nothing to complete after it.
        assert_eq!(offered(&Model::new(), "t", None), Completion::None);
    }

    #[test]
    fn the_first_argument_is_completed_with_the_trees_it_begins() {
        let model = Model::new();
        let first = |typed: Option<&str>| {
            let arg = typed.map(|a| parse_args(a).unwrap().remove(0));
            complete_arg(&model, &InputSource::None, &[], 0, arg.as_ref())
        };
        assert_eq!(
            first(None),
            expected(&["spans ", "dirs ", "fs ", "targets ", "threads "])
        );
        assert_eq!(first(Some("t")), expected(&["targets ", "threads "]));
        assert_eq!(first(Some("th")), expected(&["threads "]));
        assert_eq!(first(Some("x")), Completion::None);
        assert_eq!(first(Some("'s'")), Completion::None);
        // And a prefix after a word which names no tree is nothing to finish.
        assert_eq!(offered(&model, "x", None), Completion::None);
    }

    #[test]
    fn reset_closes_the_side_bar_whichever_tree_it_shows() {
        // The side bar is `navigate`'s, whichever of its trees it holds.
        for tree in ["spans", "dirs", "targets", "threads"] {
            let mut session = session();
            session.handle_input(&format!("navigate {tree}"), &Blind::default());
            assert!(session.has_sidebar());
            session.handle_input("reset navigate", &Blind::default());
            assert!(!session.has_sidebar(), "{tree}");
        }
    }

    mod targets {
        use super::*;

        /// A model with an event from each of six targets: two share a prefix
        /// which is not a whole module name, one is inside another, and one
        /// sorts between `app` and `app::db` by its text alone.
        fn model() -> Model {
            Model::from_lines(
                [
                    "app::db",
                    "app::dbx",
                    "app::web",
                    "demo",
                    "app::db",
                    "app::db::pool",
                    "app-cli",
                ]
                .iter()
                .map(|target| {
                    format!(r#"{{"level":"INFO","target":"{target}","fields":{{"message":"m"}}}}"#)
                }),
            )
        }

        fn opened(line: &str) -> (Session, Blind) {
            opened_over(model(), line)
        }

        /// The whole target on each line of the tree drawn, read back from how
        /// deep it is drawn and the lines above it.
        fn paths(text: &str) -> Vec<String> {
            let mut above: Vec<String> = Vec::new();
            text.lines()
                .map(|line| {
                    let name = line.trim_start_matches(['│', '├', '└', '─', ' ']);
                    let depth = (line.chars().count() - name.chars().count()) / 3;
                    above.truncate(depth);
                    let path = match above.last() {
                        Some(module) => format!("{module}::{name}"),
                        None => name.to_owned(),
                    };
                    above.push(path.clone());
                    path
                })
                .collect()
        }

        /// The target on the line the view was told to select.
        fn selected(session: &Session, view: &Blind) -> String {
            let line = view.0.borrow().as_ref().expect("a selection").line;
            paths(&session.sidebar_text()).swap_remove(line)
        }

        /// The targets drawn marked.
        fn marked(session: &Session) -> Vec<String> {
            let side_bar = session.view_state().side_bar.as_ref().unwrap();
            let paths = paths(&side_bar.display());
            side_bar
                .marked()
                .into_iter()
                .map(|i| paths[i].clone())
                .collect()
        }

        #[test]
        fn every_target_is_listed_once_with_the_modules_above_it_before_it() {
            // `app` carries no event of its own, and is listed as the module
            // the others are in. `app-cli` sorts before `app::db` by its text,
            // but is no module of `app`, so it follows everything inside
            // `app`.
            let (mut session, view) = opened("navigate targets");
            assert_eq!(
                paths(&session.sidebar_text()),
                [
                    "app",
                    "app::db",
                    "app::db::pool",
                    "app::dbx",
                    "app::web",
                    "app-cli",
                    "demo"
                ]
            );
            // The selection starts at the top, over the whole of the line.
            assert_eq!(
                *view.0.borrow(),
                Some(Selection {
                    line: 0,
                    columns: 0..3
                })
            );
            // And further down, over the name but not the tree in front of it.
            down(&mut session, &view, 2);
            assert_eq!(
                *view.0.borrow(),
                Some(Selection {
                    line: 2,
                    columns: 6..10
                })
            );
        }

        #[test]
        fn the_targets_are_drawn_as_a_tree_of_their_modules() {
            // The line down from `app` carries on past `pool`, which is in
            // `app::db`, to `dbx` and `web`; the one from `db` stops at
            // `pool`, the last thing in it.
            let (session, _) = opened("navigate targets");
            assert_eq!(
                session.sidebar_text(),
                "\
app
├─ db
│  └─ pool
├─ dbx
└─ web
app-cli
demo"
            );
        }

        #[test]
        fn an_argument_keeps_the_targets_it_is_a_prefix_of() {
            // A prefix of the text rather than of the module path: `app::db`
            // is not a module of `app::d`, and is still listed under it.
            // And the modules above a target are listed only where they start
            // with it too.
            // `app` is not listed, so `app::db` and `app::dbx` are roots of
            // their own.
            let (session, _) = opened("navigate targets app::d");
            assert_eq!(session.sidebar_text(), "app::db\n└─ pool\napp::dbx");
            assert_eq!(
                session.view_state().side_bar.as_ref().unwrap().title(),
                "Targets `app::d`..."
            );
            // Held anywhere but the front is not enough.
            let (session, _) = opened("navigate targets db");
            assert_eq!(session.sidebar_text(), "No targets starting with `db`.");
        }

        #[test]
        fn a_model_with_no_targets_says_so_rather_than_showing_an_empty_panel() {
            let (mut session, view) = opened_over(Model::new(), "navigate targets");
            assert_eq!(session.sidebar_text(), "No targets.");
            assert_eq!(*view.0.borrow(), None);
            // And a key which would pick a target picks nothing.
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter, None);
        }

        #[test]
        fn anything_but_one_atom_is_an_error() {
            let Err(error) = exec_args(&Command::navigate(), "targets a b") else {
                panic!("`targets` takes one prefix");
            };
            assert_eq!(error.message(), "Unexpected argument: atomic argument: `b`");
            assert!(exec_args(&Command::navigate(), "targets (a b)").is_err());
        }

        #[test]
        fn up_and_down_move_the_selection_and_stop_at_either_end() {
            let (mut session, view) = opened("navigate targets");
            session.press_key(Key::Up, &view);
            assert_eq!(selected(&session, &view), "app");
            down(&mut session, &view, 10);
            assert_eq!(selected(&session, &view), "demo");
            session.press_key(Key::Up, &view);
            assert_eq!(selected(&session, &view), "app-cli");
        }

        #[test]
        fn a_target_arriving_in_front_of_the_selection_does_not_move_it() {
            // The list is read again from the model as it grows, and the
            // target the keys are on is the one to stay on, not the line.
            let (mut session, view) = opened("navigate targets");
            session.press_key(Key::Down, &view);
            assert_eq!(selected(&session, &view), "app::db");

            let event =
                serde_json::from_str(r#"{"level":"INFO","target":"aaa","fields":{"message":"m"}}"#)
                    .unwrap();
            session.model.push(&event);
            session.handle_input("search m", &view);
            assert_eq!(selected(&session, &view), "app::db");
            assert!(session.sidebar_text().starts_with("aaa\n"));
        }

        #[test]
        fn enter_and_space_toggle_the_selected_target_in_the_filter() {
            let (mut session, view) = opened("navigate targets");
            down(&mut session, &view, 3);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"target == "app::dbx""#);
            assert_eq!(marked(&session), ["app::dbx"]);

            session.press_key(Key::Down, &view);
            session.press_key(Key::Char(' '), &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(target == "app::dbx") | (target == "app::web")"#
            );
            assert_eq!(marked(&session), ["app::dbx", "app::web"]);

            session.press_key(Key::Up, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"target == "app::web""#);
            session.press_key(Key::Down, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), "");
            assert!(marked(&session).is_empty());
        }

        #[test]
        fn walking_the_history_marks_the_targets_of_the_filter_on_the_screen() {
            // The marks say what a pick will be run against, which in the
            // middle of a walk is the frame on the screen rather than the
            // newest state: marked from the newest, a pick of a target drawn
            // in bold would add it rather than take it out.
            let (mut session, view) = opened("navigate targets");
            down(&mut session, &view, 3);
            session.press_key(Key::Enter, &view);
            session.press_key(Key::Down, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(marked(&session), ["app::dbx", "app::web"]);

            session.history_prev(&view);
            assert_eq!(session.state.filter_text(), r#"target == "app::dbx""#);
            assert_eq!(marked(&session), ["app::dbx"]);
            session.history_prev(&view);
            assert!(marked(&session).is_empty());

            // And a pick from there is run from there.
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"target == "app::web""#);
            assert_eq!(marked(&session), ["app::web"]);
        }

        #[test]
        fn a_module_with_targets_inside_it_is_picked_as_a_prefix_of_them() {
            let (mut session, view) = opened("navigate targets");
            down(&mut session, &view, 2);
            session.press_key(Key::Enter, &view);
            session.press_key(Key::Down, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(target == "app::db::pool") | (target == "app::dbx")"#
            );

            // `app::db::pool` is inside `app::db` and is taken out, since the
            // prefix takes it in; `app::dbx` starts with the same text but is
            // no module of it, and stays.
            session.press_key(Key::Up, &view);
            session.press_key(Key::Up, &view);
            assert_eq!(selected(&session, &view), "app::db");
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(target == "app::dbx") | (target >>> "app::db")"#
            );
            assert_eq!(marked(&session), ["app::db", "app::dbx"]);

            // Taken out, it is taken out and nothing more: what it took out is
            // not put back.
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"target == "app::dbx""#);
            assert_eq!(marked(&session), ["app::dbx"]);
        }

        #[test]
        fn a_toggle_is_a_filter_line_in_the_history() {
            // So that it can be walked back like any other filter, under the
            // line which would have done the same.
            let (mut session, view) = opened("navigate targets");
            down(&mut session, &view, 3);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.history_indicator(),
                None,
                "the session is at the newest end"
            );
            assert_eq!(
                session
                    .history()
                    .input_into(session.history().frames().len()),
                r#"filter target == "app::dbx""#
            );
            // And the side bar is still open, with the selection where it was.
            assert!(session.has_sidebar());
            assert_eq!(selected(&session, &view), "app::dbx");
        }

        #[test]
        fn the_targets_in_the_filter_are_marked_however_it_was_written() {
            // Typed rather than picked, and the other way round: what is
            // marked is what the filter holds the events to.
            let (mut session, view) =
                opened(r#"filter level == info & ("demo" == target | target == 'app::web')"#);
            session.handle_input("navigate targets", &view);
            assert_eq!(marked(&session), ["app::web", "demo"]);
        }

        #[test]
        fn a_target_outside_the_top_level_conjunction_is_not_marked() {
            // Neither of these holds the events to the target: one lets every
            // other target's events through beside a warning, the other shows
            // all but that target.
            for filter in [
                r#"level == warn | target == demo"#,
                r#"!(target == demo)"#,
                r#"target != demo"#,
                // The targets `demo` starts with, not the ones starting with
                // it.
                r#""demo" >>> target"#,
            ] {
                let (mut session, view) = opened(&format!("filter {filter}"));
                session.handle_input("navigate targets", &view);
                assert!(marked(&session).is_empty(), "{filter}");
            }
        }

        #[test]
        fn the_argument_is_completed_with_the_targets_it_begins() {
            let model = model();
            assert_eq!(
                offered(&model, "targets", None),
                expected(&[
                    "'app-cli' ",
                    "app::db ",
                    "app::db::pool ",
                    "app::dbx ",
                    "app::web ",
                    "demo "
                ])
            );
            // After a prefix of the word as much as after the word.
            assert_eq!(offered(&model, "ta", Some("d")), expected(&["demo "]));
            // Typed as a path, in quotes or not, and with the `::` still open
            // at the end of the line.
            for typed in ["app::d", "'app::d'", "app::db", "app::"] {
                let want: &[&str] = match typed {
                    "app::" => &["app::db ", "app::db::pool ", "app::dbx ", "app::web "],
                    _ => &["app::db ", "app::db::pool ", "app::dbx "],
                };
                assert_eq!(
                    offered(&model, "targets", Some(typed)),
                    expected(want),
                    "{typed}"
                );
            }
            let before = parse_args("targets app").unwrap();
            assert_eq!(
                complete_arg(&model, &InputSource::None, &before, 2, None),
                Completion::None
            );
        }

        #[test]
        fn a_target_which_is_no_plain_module_path_is_completed_in_quotes() {
            // A word, or words joined by `::`, reads back bare; anything else
            // has to be quoted to be one argument.
            assert_eq!(typed_target("demo"), "demo");
            assert_eq!(typed_target("my_crate.v2"), "my_crate.v2");
            assert_eq!(typed_target("app::db"), "app::db");
            assert_eq!(typed_target("a b"), "'a b'");
            assert_eq!(typed_target("app-cli"), "'app-cli'");
            // Not a path: `::` has a word on either side of it.
            assert_eq!(typed_target("a::"), "'a::'");
            assert_eq!(typed_target("::a"), "'::a'");
            assert_eq!(typed_target("a:b"), "'a:b'");
            // And what is offered is one argument, which runs.
            for target in ["demo", "app::db", "a::", "app-cli"] {
                let typed = typed_target(target);
                assert_eq!(parse_args(&typed).unwrap().len(), 1);
                let mut session = Session::new(InputSource::None, model(), None);
                exec(
                    &mut session,
                    &Command::navigate(),
                    &format!("targets {typed}"),
                )
                .unwrap();
            }
        }
    }

    mod dirs {
        use super::*;

        /// A model with an event from each of six files: two share a prefix
        /// which is not a whole directory name, one directory is inside
        /// another, one path is absolute, and one sorts between `src` and
        /// `src/data` by its text alone.
        fn model() -> Model {
            Model::from_lines(
                [
                    "src/data/model.rs",
                    "src/datax.rs",
                    "src/main.rs",
                    "build.rs",
                    "src/data/model.rs",
                    "src/data/json/de.rs",
                    "src-gen.rs",
                    "/rustc/lib.rs",
                ]
                .iter()
                .map(|file| {
                    format!(r#"{{"level":"INFO","filename":"{file}","fields":{{"message":"m"}}}}"#)
                }),
            )
        }

        fn opened(line: &str) -> (Session, Blind) {
            opened_over(model(), line)
        }

        #[test]
        fn the_files_are_drawn_as_a_tree_of_their_directories() {
            // The absolute path's first level is empty, and is not drawn as a
            // line of its own: `/rustc` is a root, shown whole. `src-gen.rs`
            // sorts before `src/data` by its text, but is not in `src`.
            let (session, _) = opened("navigate dirs");
            assert_eq!(
                session.sidebar_text(),
                "\
/rustc
└─ lib.rs
build.rs
src
├─ data
│  ├─ json
│  │  └─ de.rs
│  └─ model.rs
├─ datax.rs
└─ main.rs
src-gen.rs"
            );
        }

        #[test]
        fn an_argument_keeps_the_files_it_is_a_prefix_of() {
            // A prefix of the text rather than of the directory:
            // `src/datax.rs` is not in `src/data`, and is still listed under
            // it.
            let (session, _) = opened("navigate fs 'src/data'");
            assert_eq!(
                session.sidebar_text(),
                "src/data\n├─ json\n│  └─ de.rs\n└─ model.rs\nsrc/datax.rs"
            );
            assert_eq!(
                session.view_state().side_bar.as_ref().unwrap().title(),
                "Files `src/data`..."
            );
            let (session, _) = opened("navigate dirs data");
            assert_eq!(session.sidebar_text(), "No files starting with `data`.");
        }

        #[test]
        fn a_model_with_no_files_says_so_rather_than_showing_an_empty_panel() {
            let (mut session, view) = opened_over(Model::new(), "navigate dirs");
            assert_eq!(session.sidebar_text(), "No files.");
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter, None);
        }

        #[test]
        fn anything_but_one_atom_is_an_error() {
            assert!(exec_args(&Command::navigate(), "dirs a b").is_err());
            assert!(exec_args(&Command::navigate(), "dirs (a b)").is_err());
            // Not a path of modules, which a file never is.
            assert!(exec_args(&Command::navigate(), "dirs a::b").is_err());
        }

        #[test]
        fn enter_toggles_a_file_or_a_directory_in_the_filter() {
            let (mut session, view) = opened("navigate dirs");
            // `src/data/model.rs`.
            down(&mut session, &view, 7);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"filename == "src/data/model.rs""#
            );
            assert_eq!(marked_lines(&session), [7]);

            // `src/data` takes it out, since the prefix takes it in;
            // `datax.rs` starts with the same text but is not in it.
            down(&mut session, &view, 1);
            session.press_key(Key::Enter, &view);
            for _ in 0..4 {
                session.press_key(Key::Up, &view);
            }
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(filename == "src/datax.rs") | (filename >>> "src/data")"#
            );
            assert_eq!(marked_lines(&session), [4, 8]);

            // The absolute path is picked by the whole of its directory.
            for _ in 0..4 {
                session.press_key(Key::Up, &view);
            }
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"((filename == "src/datax.rs") | (filename >>> "src/data")) | (filename >>> "/rustc")"#
            );
        }

        #[test]
        fn the_argument_is_completed_with_the_files_it_begins() {
            let model = model();
            assert_eq!(
                offered(&model, "dirs", None),
                expected(&[
                    "'/rustc/lib.rs' ",
                    "build.rs ",
                    "'src-gen.rs' ",
                    "'src/data/json/de.rs' ",
                    "'src/data/model.rs' ",
                    "'src/datax.rs' ",
                    "'src/main.rs' ",
                ])
            );
            assert_eq!(
                offered(&model, "fs", Some("'src/d'")),
                expected(&[
                    "'src/data/json/de.rs' ",
                    "'src/data/model.rs' ",
                    "'src/datax.rs' ",
                ])
            );
            assert_eq!(offered(&model, "dirs", Some("b")), expected(&["build.rs "]));
            let before = parse_args("dirs b").unwrap();
            assert_eq!(
                complete_arg(&model, &InputSource::None, &before, 2, None),
                Completion::None
            );
        }

        #[test]
        fn what_is_offered_is_one_argument_which_runs() {
            assert_eq!(typed("build.rs"), "build.rs");
            assert_eq!(typed("src/main.rs"), "'src/main.rs'");
            assert_eq!(typed(".hidden"), "'.hidden'");
            for file in ["build.rs", "src/main.rs", "/a/b.rs", "it's/a.rs"] {
                let typed = typed(file);
                let args = parse_args(&typed).unwrap();
                assert_eq!(args.len(), 1);
                let mut session = Session::new(InputSource::None, model(), None);
                exec(&mut session, &Command::navigate(), &format!("dirs {typed}")).unwrap();
            }
        }
    }

    mod spans {
        use super::*;
        use crate::data::display::{Cache, DataKind};

        /// A model whose spans start in an order other than their names':
        /// `startup` before `serve`. Two `serve |> request` spans differ by
        /// their fields, each with a span inside it; `request` is inside
        /// `startup` too, as a different span; and one event is in no span.
        ///
        /// The three `request`s are numbered in the order they were seen:
        /// `request.0` and `request.1` in `serve`, `request.2` in `startup`.
        fn model() -> Model {
            Model::from_lines(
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
                format!(
                    r#"{{"timestamp":"2026-08-24T07:04:0{second}Z","level":"INFO","fields":{{"message":"m"}},"spans":{spans}}}"#
                )
            }),
            )
        }

        fn opened(line: &str) -> (Session, Blind) {
            opened_over(model(), line)
        }

        #[test]
        fn the_spans_are_drawn_as_a_tree_in_alphabetical_order() {
            // By id rather than by when they started, which puts `startup`
            // first. The two `serve |> request` spans are a line each, told
            // apart by their numbered ids, with what is inside each under it.
            let (session, _) = opened("navigate spans");
            assert_eq!(
                session.sidebar_text(),
                "\
<no span>
serve
├─ request [request.0]
│  └─ cache
└─ request [request.1]
   └─ query
startup
└─ request [request.2]"
            );
        }

        #[test]
        fn a_span_s_id_is_in_bold() {
            // At the start of the name where no other span shares it, and in
            // the brackets where it has to be drawn with its number -- the
            // number too, since it is part of what is typed.
            let (session, _) = opened("navigate spans");
            let text = session.sidebar_text();
            let lines: Vec<&str> = text.lines().collect();
            let bold: Vec<String> = session
                .view_state()
                .side_bar
                .as_ref()
                .unwrap()
                .bold()
                .into_iter()
                .map(|(line, columns)| {
                    lines[line]
                        .chars()
                        .skip(columns.start)
                        .take(columns.len())
                        .collect()
                })
                .collect();
            assert_eq!(
                bold,
                [
                    "serve",
                    "request.0",
                    "cache",
                    "request.1",
                    "query",
                    "startup",
                    "request.2"
                ]
            );
        }

        #[test]
        fn a_name_sharing_only_part_of_its_first_eight_characters_is_not_numbered() {
            // `transaction` and `transmit` share five characters, so each id
            // is drawn without its `.0`, bold over the name's first eight.
            // Only names whose eight are the same -- `connecti` -- are drawn
            // with their numbers.
            let model = Model::from_lines(
                ["transaction", "transmit", "connection_a", "connection_b"].map(|name| {
                    format!(r#"{{"level":"INFO","fields":{{}},"spans":[{{"name":"{name}"}}]}}"#)
                }),
            );
            let (session, _) = opened_over(model, "navigate spans");
            assert_eq!(
                session.sidebar_text(),
                "connection_a [connecti.0]\nconnection_b [connecti.1]\ntransaction\ntransmit"
            );
            let bold = session.view_state().side_bar.as_ref().unwrap().bold();
            assert_eq!(bold, [(0, 14..24), (1, 14..24), (2, 0..8), (3, 0..8)]);
        }

        #[test]
        fn with_every_event_in_a_span_there_is_no_line_for_none() {
            let model =
                Model::from_lines([r#"{"level":"INFO","fields":{},"spans":[{"name":"a"}]}"#]);
            let (session, _) = opened_over(model, "navigate spans");
            assert_eq!(session.sidebar_text(), "a");
        }

        #[test]
        fn an_argument_keeps_the_spans_whose_path_it_begins() {
            // Each `request` is left at the top, drawn with the name of the
            // level above it rather than its id. `serve` is typed without its
            // `.0`, as it is drawn.
            let (session, _) = opened("navigate spans 'serve |> r'");
            assert_eq!(
                session.sidebar_text(),
                "\
serve |> request [request.0]
└─ cache
serve |> request [request.1]
└─ query"
            );
            assert_eq!(
                session.view_state().side_bar.as_ref().unwrap().title(),
                "Spans `serve.0 |> r`..."
            );
            // The line for no span goes with the rest.
            let (session, _) = opened("navigate spans x");
            assert_eq!(session.sidebar_text(), "No spans starting with `x`.");
        }

        #[test]
        fn a_model_with_no_events_says_so_rather_than_showing_an_empty_panel() {
            let (mut session, view) = opened_over(Model::new(), "navigate spans");
            assert_eq!(session.sidebar_text(), "No spans.");
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter, None);
        }

        #[test]
        fn anything_but_one_atom_is_an_error() {
            assert!(exec_args(&Command::navigate(), "spans a b").is_err());
            assert!(exec_args(&Command::navigate(), "spans (a b)").is_err());
            assert!(exec_args(&Command::navigate(), "spans a::b").is_err());
        }

        #[test]
        fn enter_toggles_a_span_or_no_span_in_the_filter() {
            let (mut session, view) = opened("navigate spans");
            // `serve |> request.1 |> query`, by ids.
            down(&mut session, &view, 5);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"span == "serve.0 |> request.1 |> query.0""#
            );
            assert_eq!(marked_lines(&session), [5]);

            // `serve |> request.1` takes it out, since it takes in everything
            // inside it.
            session.press_key(Key::Up, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"span >>> "serve.0 |> request.1""#
            );
            assert_eq!(marked_lines(&session), [4]);

            // No span is ORed on like any other, as the test for no span.
            for _ in 0..4 {
                session.press_key(Key::Up, &view);
            }
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(span >>> "serve.0 |> request.1") | (!span)"#
            );
            assert_eq!(marked_lines(&session), [0, 4]);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"span >>> "serve.0 |> request.1""#
            );

            // `startup |> request.2` is not inside `serve`, and stays apart
            // from it.
            session.press_key(Key::Enter, &view);
            down(&mut session, &view, 7);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"((span >>> "serve.0 |> request.1") | (!span)) | (span == "startup.0 |> request.2")"#
            );
            assert_eq!(marked_lines(&session), [0, 4, 7]);
        }

        #[test]
        fn a_span_typed_without_its_nought_is_the_one_listed() {
            // The side bar draws `serve` with no `.0`, so that is how it is
            // typed; left as typed, it would be in bold nowhere, and picking
            // its line would add it a second time.
            let (mut session, view) = opened("filter span >>> 'serve'");
            session.handle_input("navigate spans", &view);
            assert_eq!(marked_lines(&session), [1]);
            down(&mut session, &view, 1);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter, None);
        }

        #[test]
        fn a_filter_picked_from_the_list_keeps_the_events_it_names() {
            // `serve |> request.0`: its own event and the one in `cache`
            // inside it, and not the one in `request.1` beside it, which has
            // the same name.
            let (mut session, view) = opened("navigate spans");
            down(&mut session, &view, 2);
            session.press_key(Key::Enter, &view);
            let DataKind::Table(table) = Cache::new().render(&session.model, &session.state).kind
            else {
                panic!("not a table");
            };
            assert_eq!(table.rows.len(), 2);
        }

        #[test]
        fn the_argument_is_completed_with_the_span_paths_it_begins() {
            let model = model();
            assert_eq!(
                offered(&model, "spans", Some("s")),
                expected(&[
                    "serve.0 ",
                    "'serve.0 |> request.0' ",
                    "'serve.0 |> request.0 |> cache.0' ",
                    "'serve.0 |> request.1' ",
                    "'serve.0 |> request.1 |> query.0' ",
                    "startup.0 ",
                    "'startup.0 |> request.2' ",
                ])
            );
            assert_eq!(
                offered(&model, "spans", Some("'serve |> request.1 |> q'")),
                expected(&["'serve.0 |> request.1 |> query.0' "])
            );
            // The line for no span is not a span to name.
            assert_eq!(offered(&model, "spans", Some("'<'")), Completion::None);
        }
    }

    mod threads {
        use super::*;

        /// A model whose threads are: two workers sharing a name, with ids
        /// either side of `main`'s; one with a name and no id; one with an id
        /// and no name; and one named `7`, which the table draws the same
        /// as the thread numbered 7. One event is on no thread.
        fn model() -> Model {
            Model::from_lines([
                r#"{"level":"INFO","fields":{"message":"a"},"threadName":"worker","threadId":"ThreadId(3)"}"#,
                r#"{"level":"INFO","fields":{"message":"b"},"threadName":"main","threadId":"ThreadId(1)"}"#,
                r#"{"level":"INFO","fields":{"message":"c"},"threadName":"worker","threadId":"ThreadId(2)"}"#,
                r#"{"level":"INFO","fields":{"message":"d"},"threadName":"solo"}"#,
                r#"{"level":"INFO","fields":{"message":"e"},"threadId":"ThreadId(9)"}"#,
                r#"{"level":"INFO","fields":{"message":"f"}}"#,
            ])
        }

        fn opened(line: &str) -> (Session, Blind) {
            opened_over(model(), line)
        }

        /// The messages of the events the filter keeps.
        fn shown(session: &Session) -> Vec<String> {
            use crate::data::display::{Cache, DataKind};
            let data = Cache::new().render(&session.model, &session.state);
            let DataKind::Table(table) = data.kind else {
                panic!("not a table");
            };
            let message = data.headers.iter().position(|h| h == "message").unwrap();
            table.rows.iter().map(|r| r[message].clone()).collect()
        }

        #[test]
        fn the_threads_are_listed_flat_in_the_order_of_their_ids() {
            // A thread with no id first, as the model orders it; the workers
            // are one line, where the first of them is.
            let (session, view) = opened("navigate threads");
            assert_eq!(session.sidebar_text(), "<no thread>\nsolo\nmain\nworker\n9");
            let sidebar = session.view_state().side_bar.as_ref().unwrap();
            assert_eq!(sidebar.title(), "Threads");
            assert_eq!(
                *view.0.borrow(),
                Some(Selection {
                    line: 0,
                    columns: 0..11
                })
            );
        }

        #[test]
        fn a_thread_whose_name_has_a_separator_in_it_is_no_tree() {
            // `tokio::worker` is a thread's name, not a module path.
            let model = Model::from_lines([
                r#"{"level":"INFO","fields":{},"threadName":"tokio","threadId":"ThreadId(1)"}"#,
                r#"{"level":"INFO","fields":{},"threadName":"tokio::worker","threadId":"ThreadId(2)"}"#,
            ]);
            let (session, _) = opened_over(model, "navigate threads");
            assert_eq!(session.sidebar_text(), "tokio\ntokio::worker");
        }

        #[test]
        fn an_argument_keeps_the_threads_it_is_a_prefix_of() {
            let (session, _) = opened("navigate threads w");
            assert_eq!(session.sidebar_text(), "worker");
            let (session, _) = opened("navigate threads x");
            assert_eq!(session.sidebar_text(), "No threads starting with `x`.");
            let (session, _) = opened_over(Model::new(), "navigate threads");
            assert_eq!(session.sidebar_text(), "No threads.");
        }

        #[test]
        fn a_thread_is_toggled_in_the_filter_by_its_name() {
            // Both workers, whichever id each has.
            let (mut session, view) = opened("navigate threads");
            down(&mut session, &view, 3);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"thread == "worker""#);
            assert_eq!(shown(&session), ["a", "c"]);
            assert_eq!(marked_lines(&session), [3]);

            // A second is ORed on, and taken out again on its own.
            session.press_key(Key::Up, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(
                session.state.filter_text(),
                r#"(thread == "worker") | (thread == "main")"#
            );
            assert_eq!(marked_lines(&session), [2, 3]);
            session.press_key(Key::Down, &view);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"thread == "main""#);
        }

        #[test]
        fn a_thread_with_no_name_is_toggled_by_its_id_as_a_number() {
            // Quoted, `9` would be the name `9`, which no thread has.
            let (mut session, view) = opened("navigate threads");
            down(&mut session, &view, 4);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), "thread == 9");
            assert_eq!(shown(&session), ["e"]);
            assert_eq!(marked_lines(&session), [4]);
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), "");
        }

        #[test]
        fn a_thread_named_as_a_number_is_asked_for_by_its_name() {
            // No thread is numbered 7 without a name, so `7` is a name.
            let model = Model::from_lines([
                r#"{"level":"INFO","fields":{"message":"named"},"threadName":"7","threadId":"ThreadId(1)"}"#,
                r#"{"level":"INFO","fields":{"message":"numbered"},"threadName":"x","threadId":"ThreadId(7)"}"#,
            ]);
            let (mut session, view) = opened_over(model, "navigate threads");
            assert_eq!(session.sidebar_text(), "7\nx");
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), r#"thread == "7""#);
            assert_eq!(shown(&session), ["named"]);
        }

        #[test]
        fn no_thread_is_toggled_as_not_thread() {
            let (mut session, view) = opened("navigate threads");
            session.press_key(Key::Enter, &view);
            assert_eq!(session.state.filter_text(), "!thread");
            assert_eq!(shown(&session), ["f"]);
            assert_eq!(marked_lines(&session), [0]);
        }

        #[test]
        fn the_threads_in_the_filter_are_marked_however_it_was_written() {
            // Typed rather than picked: a name either way round, and an id as
            // the number it is.
            let (mut session, view) =
                opened(r#"filter level == info & (main == thread | thread == 9)"#);
            session.handle_input("navigate threads", &view);
            assert_eq!(marked_lines(&session), [2, 4]);
            // `>>>` asks for no line of a flat list, which has no levels for
            // it to take in: `worker` is not marked.
            let (mut session, view) = opened(r#"filter thread >>> "wor""#);
            session.handle_input("navigate threads", &view);
            assert!(marked_lines(&session).is_empty());
        }

        #[test]
        fn the_argument_is_completed_with_the_threads_it_begins() {
            let model = model();
            assert_eq!(
                offered(&model, "threads", None),
                expected(&["solo ", "main ", "worker ", "9 "])
            );
            assert_eq!(offered(&model, "th", Some("m")), expected(&["main "]));
        }
    }
}
