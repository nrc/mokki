use super::column_tree::{self, Axis};
use crate::{
    UserError,
    cmd::{Column, Command, args::ParsedArg},
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

/// The targets, as modules: a target is typed as the path it is.
pub(super) static TARGETS: Axis = Axis {
    column: Column::Target,
    separator: "::",
    none: None,
    values: targets_of,
    paths: true,
    command: "targets",
    title: "Targets",
    noun: "targets",
};

fn targets_of(model: &Model) -> Vec<String> {
    model.targets().to_vec()
}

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

fn complete_arg(
    model: &Model,
    _input: &InputSource,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    column_tree::complete(model, &TARGETS, index, arg)
}

fn targets(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    column_tree::open(session, &args, &TARGETS)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::session::Blind;
    use crate::{
        cmd::{
            args::parse_args,
            cmds::{exec, exec_args, typed_target},
        },
        session::{Key, Selection, SidebarOverflow},
    };

    /// A model with an event from each of six targets: two share a prefix
    /// which is not a whole module name, one is inside another, and one sorts
    /// between `app` and `app::db` by its text alone.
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

    /// A session over [`model`] with `line` run in it.
    fn opened(line: &str) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model(), None);
        let view = Blind::default();
        session.handle_input(line, &view);
        (session, view)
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

    fn down(session: &mut Session, view: &Blind, times: usize) {
        for _ in 0..times {
            session.press_key(Key::Down, view);
        }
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
        // `app::db`, to `dbx` and `web`; the one from `db` stops at `pool`,
        // the last thing in it.
        let (session, _) = opened("targets");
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
        // A prefix of the text rather than of the module path: `app::db` is
        // not a module of `app::d`, and is still listed under it.
        // And the modules above a target are listed only where they start
        // with it too.
        // `app` is not listed, so `app::db` and `app::dbx` are roots of their
        // own.
        let (session, _) = opened("targets app::d");
        assert_eq!(session.sidebar_text(), "app::db\n└─ pool\napp::dbx");
        assert_eq!(
            session.view_state().side_bar.as_ref().unwrap().title(),
            "Targets `app::d`..."
        );
        // Held anywhere but the front is not enough.
        let (session, _) = opened("targets db");
        assert_eq!(session.sidebar_text(), "No targets starting with `db`.");
    }

    #[test]
    fn a_model_with_no_targets_says_so_rather_than_showing_an_empty_panel() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("targets", &view);
        assert_eq!(session.sidebar_text(), "No targets.");
        assert_eq!(*view.0.borrow(), None);
        // And a key which would pick a target picks nothing.
        session.press_key(Key::Enter, &view);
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
        session.press_key(Key::Up, &view);
        assert_eq!(selected(&session, &view), "app");
        down(&mut session, &view, 10);
        assert_eq!(selected(&session, &view), "demo");
        session.press_key(Key::Up, &view);
        assert_eq!(selected(&session, &view), "app-cli");
    }

    #[test]
    fn a_target_arriving_in_front_of_the_selection_does_not_move_it() {
        // The list is read again from the model as it grows, and the target
        // the keys are on is the one to stay on, not the line.
        let (mut session, view) = opened("targets");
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
        let (mut session, view) = opened("targets");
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
        // The marks say what a pick will be run against, which in the middle
        // of a walk is the frame on the screen rather than the newest state:
        // marked from the newest, a pick of a target drawn in bold would add
        // it rather than take it out.
        let (mut session, view) = opened("targets");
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
        let (mut session, view) = opened("targets");
        down(&mut session, &view, 2);
        session.press_key(Key::Enter, &view);
        session.press_key(Key::Down, &view);
        session.press_key(Key::Enter, &view);
        assert_eq!(
            session.state.filter_text(),
            r#"(target == "app::db::pool") | (target == "app::dbx")"#
        );

        // `app::db::pool` is inside `app::db` and is taken out, since the
        // prefix takes it in; `app::dbx` starts with the same text but is no
        // module of it, and stays.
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
        // So that it can be walked back like any other filter, under the line
        // which would have done the same.
        let (mut session, view) = opened("targets");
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
