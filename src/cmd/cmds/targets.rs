use super::column_tree::{Axis, ColumnTree, tree_of};
use crate::{
    UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind},
        quote,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, tree::TreeSidebar},
};

impl Command {
    pub const fn targets() -> Self {
        Command {
            name: "targets",
            aliases: &["mods"],
            help: "Open the targets sidebar, listing the targets of the events.

PREFIX: list only the targets which start with this text. A module path needs no quotes: `targets app::db`.

The targets are drawn as a tree of modules, with every module above a target in it too. Up and down move through the list, and left and right collapse and expand a module, one level at a time; a collapsed module is marked `▸`. enter or space adds the selected target to the filter, or takes it out again. A module with others inside it is added as `target >>> 'name'`, taking out the ones inside it. Adding a target takes out the modules above it. The targets in the filter are ORed together, and ANDed with the rest of the filter. The ones already in it are shown in bold.
",
            signature: "targets [PREFIX]?",
            // Opening the side bar changes nothing to walk back to; a target
            // picked in it is a `filter` line, which is.
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: targets,
            complete_arg,
        }
    }
}

/// The targets the argument could be finished as.
///
/// The argument is a prefix rather than a whole target, but a whole target is
/// still the likeliest thing to want there, and a module path is long to type.
fn complete_arg(
    model: &Model,
    _input: &InputSource,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    if index > 0 {
        return Completion::None;
    }
    let typed = match arg.map(|a| &a.kind) {
        None => String::new(),
        Some(ParsedArgKind::Atom(a)) => a.text.clone(),
        Some(ParsedArgKind::Path(p)) => p.text(),
        Some(_) => return Completion::None,
    };

    model
        .targets()
        .iter()
        .filter(|t| t.starts_with(&typed))
        .map(|t| format!("{} ", typed_target(t)))
        .collect::<Vec<_>>()
        .into()
}

/// A target as it has to be typed to be one argument: bare when it is a plain
/// word or words joined by `::`, which read back as an atom or a path of the
/// same text, and quoted when it holds anything else.
fn typed_target(target: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    // `.` carries a word on but does not start one.
    let bare = target
        .split("::")
        .all(|w| w.starts_with(word) && w.chars().all(|c| word(c) || c == '.'));
    match bare {
        true => target.to_owned(),
        false => quote(target, '\''),
    }
}

fn targets(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let prefix = match args.first() {
        None => None,
        Some(arg) => match &arg.kind {
            ParsedArgKind::Atom(a) => Some(a.text.clone()),
            ParsedArgKind::Path(p) => Some(p.text()),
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
                column: Column::Target,
                separator: "::",
                none: None,
            },
            "targets",
            "Targets",
            "targets",
            |model| tree_of(model.targets(), "::"),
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
        cmd::{
            args::parse_args,
            cmds::{exec, exec_args},
        },
        data::json,
        session::{Key, KeyPress, Selection, SidebarOverflow, View, ViewState},
    };

    /// A model with an event from each of six targets: two share a prefix
    /// which is not a whole module name, one is inside another, and one sorts
    /// between `app` and `app::db` by its text alone.
    fn model() -> Model {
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
            let line =
                format!(r#"{{"level":"INFO","target":"{target}","fields":{{"message":"m"}}}}"#);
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

    /// A session over [`model`] with `line` run in it.
    fn opened(line: &str) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model(), None);
        let view = Blind::default();
        session.handle_input(line, &view);
        (session, view)
    }

    fn press(session: &mut Session, view: &Blind, key: Key) {
        let key = KeyPress {
            key,
            ctrl: false,
            shift: false,
        };
        session.press(key, view);
    }

    fn panel(session: &Session) -> String {
        session.view_state().side_bar.as_ref().unwrap().display()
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
        paths(&panel(session)).swap_remove(line)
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

    fn down(session: &mut Session, view: &Blind, times: usize) {
        for _ in 0..times {
            press(session, view, Key::Down);
        }
    }

    fn filter(session: &Session) -> String {
        session
            .state
            .filter
            .as_ref()
            .map_or(String::new(), |p| p.to_string())
    }

    #[test]
    fn targets_opens_a_list_which_takes_the_keys() {
        let view = exec_args(&Command::targets(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert_eq!(sidebar.title(), "Targets");
        assert!(sidebar.takes_focus());
        assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
        // The alias is the other word which reaches it.
        assert_eq!(
            crate::cmd::Dispatcher {}
                .lookup_cmd_for_completion("mods")
                .unwrap()
                .name,
            "targets"
        );
    }

    #[test]
    fn every_target_is_listed_once_with_the_modules_above_it_before_it() {
        // `app` carries no event of its own, and is listed as the module the
        // others are in. `app-cli` sorts before `app::db` by its text, but is
        // no module of `app`, so it follows everything inside `app`.
        let (mut session, view) = opened("targets");
        assert_eq!(
            paths(&panel(&session)),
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
        // `app::db`, to `dbx` and `web`; the one from `db` stops at `pool`,
        // the last thing in it.
        let (session, _) = opened("targets");
        assert_eq!(
            panel(&session),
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
        // A prefix of the text rather than of the module path: `app::db` is
        // not a module of `app::d`, and is still listed under it.
        // And the modules above a target are listed only where they start
        // with it too.
        // `app` is not listed, so `app::db` and `app::dbx` are roots of their
        // own.
        let (session, _) = opened("targets app::d");
        assert_eq!(panel(&session), "app::db\n└─ pool\napp::dbx");
        assert_eq!(
            session.view_state().side_bar.as_ref().unwrap().title(),
            "Targets `app::d`..."
        );
        // Held anywhere but the front is not enough.
        let (session, _) = opened("targets db");
        assert_eq!(panel(&session), "No targets starting with `db`.");
    }

    #[test]
    fn a_model_with_no_targets_says_so_rather_than_showing_an_empty_panel() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("targets", &view);
        assert_eq!(panel(&session), "No targets.");
        assert_eq!(*view.0.borrow(), None);
        // And a key which would pick a target picks nothing.
        press(&mut session, &view, Key::Enter);
        assert_eq!(session.state.filter, None);
    }

    #[test]
    fn anything_but_one_atom_is_an_error() {
        let Err(error) = exec_args(&Command::targets(), "a b") else {
            panic!("`targets` takes one prefix");
        };
        assert_eq!(error.message(), "Unexpected argument: atomic argument: `b`");
        assert!(exec_args(&Command::targets(), "(a b)").is_err());
    }

    #[test]
    fn up_and_down_move_the_selection_and_stop_at_either_end() {
        let (mut session, view) = opened("targets");
        press(&mut session, &view, Key::Up);
        assert_eq!(selected(&session, &view), "app");
        down(&mut session, &view, 10);
        assert_eq!(selected(&session, &view), "demo");
        press(&mut session, &view, Key::Up);
        assert_eq!(selected(&session, &view), "app-cli");
    }

    #[test]
    fn a_target_arriving_in_front_of_the_selection_does_not_move_it() {
        // The list is read again from the model as it grows, and the target
        // the keys are on is the one to stay on, not the line.
        let (mut session, view) = opened("targets");
        press(&mut session, &view, Key::Down);
        assert_eq!(selected(&session, &view), "app::db");

        let event =
            serde_json::from_str(r#"{"level":"INFO","target":"aaa","fields":{"message":"m"}}"#)
                .unwrap();
        session.model.push(&event);
        session.handle_input("search m", &view);
        assert_eq!(selected(&session, &view), "app::db");
        assert!(panel(&session).starts_with("aaa\n"));
    }

    #[test]
    fn enter_and_space_toggle_the_selected_target_in_the_filter() {
        let (mut session, view) = opened("targets");
        down(&mut session, &view, 3);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"target == "app::dbx""#);
        assert_eq!(marked(&session), ["app::dbx"]);

        press(&mut session, &view, Key::Down);
        press(&mut session, &view, Key::Char(' '));
        assert_eq!(
            filter(&session),
            r#"(target == "app::dbx") | (target == "app::web")"#
        );
        assert_eq!(marked(&session), ["app::dbx", "app::web"]);

        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"target == "app::web""#);
        press(&mut session, &view, Key::Down);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), "");
        assert!(marked(&session).is_empty());
    }

    #[test]
    fn walking_the_history_marks_the_targets_of_the_filter_on_the_screen() {
        // The marks say what a pick will be run against, which in the middle
        // of a walk is the frame on the screen rather than the newest state:
        // marked from the newest, a pick of a target drawn in bold would add
        // it rather than take it out.
        let (mut session, view) = opened("targets");
        down(&mut session, &view, 3);
        press(&mut session, &view, Key::Enter);
        press(&mut session, &view, Key::Down);
        press(&mut session, &view, Key::Enter);
        assert_eq!(marked(&session), ["app::dbx", "app::web"]);

        session.history_prev(&view);
        assert_eq!(filter(&session), r#"target == "app::dbx""#);
        assert_eq!(marked(&session), ["app::dbx"]);
        session.history_prev(&view);
        assert!(marked(&session).is_empty());

        // And a pick from there is run from there.
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"target == "app::web""#);
        assert_eq!(marked(&session), ["app::web"]);
    }

    #[test]
    fn a_module_with_targets_inside_it_is_picked_as_a_prefix_of_them() {
        let (mut session, view) = opened("targets");
        down(&mut session, &view, 2);
        press(&mut session, &view, Key::Enter);
        press(&mut session, &view, Key::Down);
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"(target == "app::db::pool") | (target == "app::dbx")"#
        );

        // `app::db::pool` is inside `app::db` and is taken out, since the
        // prefix takes it in; `app::dbx` starts with the same text but is no
        // module of it, and stays.
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        assert_eq!(selected(&session, &view), "app::db");
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"(target == "app::dbx") | (target >>> "app::db")"#
        );
        assert_eq!(marked(&session), ["app::db", "app::dbx"]);

        // Taken out, it is taken out and nothing more: what it took out is
        // not put back.
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"target == "app::dbx""#);
        assert_eq!(marked(&session), ["app::dbx"]);
    }

    #[test]
    fn a_toggle_is_a_filter_line_in_the_history() {
        // So that it can be walked back like any other filter, under the line
        // which would have done the same.
        let (mut session, view) = opened("targets");
        down(&mut session, &view, 3);
        press(&mut session, &view, Key::Enter);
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
        // Typed rather than picked, and the other way round: what is marked is
        // what the filter holds the events to.
        let (mut session, view) =
            opened(r#"filter level == info & ("demo" == target | target == 'app::web')"#);
        session.handle_input("targets", &view);
        assert_eq!(marked(&session), ["app::web", "demo"]);
    }

    #[test]
    fn a_target_outside_the_top_level_conjunction_is_not_marked() {
        // Neither of these holds the events to the target: one lets every
        // other target's events through beside a warning, the other shows all
        // but that target.
        for filter in [
            r#"level == warn | target == demo"#,
            r#"!(target == demo)"#,
            r#"target != demo"#,
            // The targets `demo` starts with, not the ones starting with it.
            r#""demo" >>> target"#,
        ] {
            let (mut session, view) = opened(&format!("filter {filter}"));
            session.handle_input("targets", &view);
            assert!(marked(&session).is_empty(), "{filter}");
        }
    }

    #[test]
    fn the_argument_is_completed_with_the_targets_it_begins() {
        let model = model();
        assert_eq!(
            complete_arg(&model, &InputSource::None, 0, None),
            Completion::from(
                [
                    "'app-cli' ",
                    "app::db ",
                    "app::db::pool ",
                    "app::dbx ",
                    "app::web ",
                    "demo "
                ]
                .map(str::to_owned)
                .to_vec()
            )
        );
        // Typed as a path, in quotes or not, and with the `::` still open at
        // the end of the line.
        for typed in ["app::d", "'app::d'", "app::db", "app::"] {
            let args = parse_args(typed).unwrap();
            let offered = complete_arg(&model, &InputSource::None, 0, args.first());
            let expected: Vec<&str> = match typed {
                "app::" => vec!["app::db ", "app::db::pool ", "app::dbx ", "app::web "],
                _ => vec!["app::db ", "app::db::pool ", "app::dbx "],
            };
            assert_eq!(
                offered,
                Completion::from(expected.into_iter().map(str::to_owned).collect::<Vec<_>>()),
                "{typed}"
            );
        }
        assert_eq!(
            complete_arg(&model, &InputSource::None, 1, None),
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
            exec(&mut session, &Command::targets(), &typed).unwrap();
        }
    }
}
