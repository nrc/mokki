use super::column_tree::ColumnTree;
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
    pub const fn dirs() -> Self {
        Command {
            name: "dirs",
            aliases: &["fs"],
            help: "Open the files sidebar, listing the source files of the events.

PREFIX: list only the files which start with this text. A path with a `/` in it has to be quoted: `dirs 'src/data'`.

The files are drawn as a tree of directories, with every directory above a file in it too. Up and down move through the list, and left and right collapse and expand a directory, one level at a time; a collapsed directory is marked `▸`. enter or space adds the selected file to the filter, or takes it out again. A directory is added as `filename >>> 'name'`, taking out the files inside it. Adding a file takes out the directories above it. The files in the filter are ORed together, and ANDed with the rest of the filter. The ones already in it are shown in bold.
",
            signature: "dirs [PREFIX]?",
            // Opening the side bar changes nothing to walk back to; a file
            // picked in it is a `filter` line, which is.
            historic: false,
            shorthand: crate::cmd::Shorthand::default(),
            exec: dirs,
            complete_arg,
        }
    }
}

/// The files the argument could be finished as.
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
        Some(_) => return Completion::None,
    };

    model
        .filenames()
        .iter()
        .filter(|f| f.starts_with(&typed))
        .map(|f| format!("{} ", typed_file(f)))
        .collect::<Vec<_>>()
        .into()
}

/// A file as it has to be typed to be one argument: bare when it is a plain
/// word, and quoted when it holds anything else -- which, in a directory, it
/// does.
fn typed_file(file: &str) -> String {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    // `.` carries a word on but does not start one.
    match file.starts_with(word) && file.chars().all(|c| word(c) || c == '.') {
        true => file.to_owned(),
        false => quote(file, '\''),
    }
}

fn dirs(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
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
            Column::Filename,
            "/",
            "Files",
            "files",
            Model::filenames,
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

    /// A model with an event from each of six files: two share a prefix which
    /// is not a whole directory name, one directory is inside another, one
    /// path is absolute, and one sorts between `src` and `src/data` by its
    /// text alone.
    fn model() -> Model {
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
            let line =
                format!(r#"{{"level":"INFO","filename":"{file}","fields":{{"message":"m"}}}}"#);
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
    fn dirs_opens_a_list_which_takes_the_keys() {
        let view = exec_args(&Command::dirs(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert_eq!(sidebar.title(), "Files");
        assert!(sidebar.takes_focus());
        assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
        // The alias is the other word which reaches it, and no other command
        // answers to it.
        assert_eq!(
            crate::cmd::Dispatcher {}
                .lookup_cmd_for_completion("fs")
                .unwrap()
                .name,
            "dirs"
        );
    }

    #[test]
    fn the_files_are_drawn_as_a_tree_of_their_directories() {
        // The absolute path's first level is empty, and is not drawn as a
        // line of its own: `/rustc` is a root, shown whole. `src-gen.rs` sorts
        // before `src/data` by its text, but is not in `src`.
        let (session, _) = opened("dirs");
        assert_eq!(
            panel(&session),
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
        // A prefix of the text rather than of the directory: `src/datax.rs`
        // is not in `src/data`, and is still listed under it.
        let (session, _) = opened("dirs 'src/data'");
        assert_eq!(
            panel(&session),
            "src/data\n├─ json\n│  └─ de.rs\n└─ model.rs\nsrc/datax.rs"
        );
        assert_eq!(
            session.view_state().side_bar.as_ref().unwrap().title(),
            "Files `src/data`..."
        );
        let (session, _) = opened("dirs data");
        assert_eq!(panel(&session), "No files starting with `data`.");
    }

    #[test]
    fn a_model_with_no_files_says_so_rather_than_showing_an_empty_panel() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("dirs", &view);
        assert_eq!(panel(&session), "No files.");
        press(&mut session, &view, Key::Enter);
        assert_eq!(session.state.filter, None);
    }

    #[test]
    fn anything_but_one_atom_is_an_error() {
        assert!(exec_args(&Command::dirs(), "a b").is_err());
        assert!(exec_args(&Command::dirs(), "(a b)").is_err());
        // Not a path of modules, which a file never is.
        assert!(exec_args(&Command::dirs(), "a::b").is_err());
    }

    #[test]
    fn enter_toggles_a_file_or_a_directory_in_the_filter() {
        let (mut session, view) = opened("dirs");
        // `src/data/model.rs`.
        down(&mut session, &view, 7);
        press(&mut session, &view, Key::Enter);
        assert_eq!(filter(&session), r#"filename == "src/data/model.rs""#);
        assert_eq!(marked(&session), [7]);

        // `src/data` takes it out, since the prefix takes it in; `datax.rs`
        // starts with the same text but is not in it.
        down(&mut session, &view, 1);
        press(&mut session, &view, Key::Enter);
        for _ in 0..4 {
            press(&mut session, &view, Key::Up);
        }
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"(filename == "src/datax.rs") | (filename >>> "src/data")"#
        );
        assert_eq!(marked(&session), [4, 8]);

        // The absolute path is picked by the whole of its directory.
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Up);
        press(&mut session, &view, Key::Enter);
        assert_eq!(
            filter(&session),
            r#"((filename == "src/datax.rs") | (filename >>> "src/data")) | (filename >>> "/rustc")"#
        );
    }

    #[test]
    fn the_argument_is_completed_with_the_files_it_begins() {
        let model = model();
        let offered = |typed: &str| {
            let args = parse_args(typed).unwrap();
            complete_arg(&model, &InputSource::None, 0, args.first())
        };
        let expected = |files: &[&str]| {
            Completion::from(files.iter().map(|f| f.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(
            complete_arg(&model, &InputSource::None, 0, None),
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
            offered("'src/d'"),
            expected(&[
                "'src/data/json/de.rs' ",
                "'src/data/model.rs' ",
                "'src/datax.rs' ",
            ])
        );
        assert_eq!(offered("b"), expected(&["build.rs "]));
        assert_eq!(
            complete_arg(&model, &InputSource::None, 1, None),
            Completion::None
        );
    }

    #[test]
    fn what_is_offered_is_one_argument_which_runs() {
        assert_eq!(typed_file("build.rs"), "build.rs");
        assert_eq!(typed_file("src/main.rs"), "'src/main.rs'");
        assert_eq!(typed_file(".hidden"), "'.hidden'");
        for file in ["build.rs", "src/main.rs", "/a/b.rs", "it's/a.rs"] {
            let typed = typed_file(file);
            let args = parse_args(&typed).unwrap();
            assert_eq!(args.len(), 1);
            let mut session = Session::new(InputSource::None, model(), None);
            exec(&mut session, &Command::dirs(), &typed).unwrap();
        }
    }
}
