use crate::{
    UserError,
    cmd::{
        Column, Command,
        args::{ParsedArg, ParsedArgKind, Symbol, shown},
        predicate::{Atom, Predicate},
        quote,
    },
    data::model::Model,
    input::InputSource,
    session::{
        Completion, History, Session, State, View,
        tree::{TreeSidebar, TreeSource, with_ancestors},
    },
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
        .show_sidebar(Box::new(TreeSidebar::new(Targets {
            prefix,
            filtered: Vec::new(),
        })));
    Ok(())
}

/// What the side bar `targets` opens lists: every target the events carry
/// which starts with the prefix, and every module above one.
///
/// The list is taken from the model on every refresh rather than once as the
/// side bar opens, since the input can grow a new target under it.
struct Targets {
    prefix: Option<String>,
    /// The targets in the filter, as of the last refresh; see
    /// [`filtered_targets`].
    filtered: Vec<String>,
}

impl TreeSource for Targets {
    fn separator(&self) -> &str {
        "::"
    }

    fn title(&self) -> String {
        match &self.prefix {
            None => "Targets".to_owned(),
            Some(prefix) => format!("Targets `{}`...", shown(prefix)),
        }
    }

    /// An input still starting up looks like this, so it has to read as an
    /// answer rather than as a panel which failed to fill.
    fn empty(&self) -> String {
        match &self.prefix {
            None => "No targets.".to_owned(),
            Some(prefix) => format!("No targets starting with `{}`.", shown(prefix)),
        }
    }

    /// The targets are marked from the filter on the screen, rather than the
    /// newest one: in the middle of a walk through the history, the table is
    /// a frame's, and a pick is run from that frame's filter.
    fn paths(
        &mut self,
        model: &Model,
        _history: &History,
        _newest: &State,
        shown: &State,
    ) -> Vec<String> {
        self.filtered = shown
            .filter
            .as_ref()
            .map(filtered_targets)
            .unwrap_or_default();
        let prefix = self.prefix.as_deref().unwrap_or("");
        let mut targets = with_ancestors(model.targets(), "::");
        targets.retain(|t| t.starts_with(prefix));
        targets
    }

    fn is_marked(&self, target: &str) -> bool {
        self.filtered.iter().any(|t| t == target)
    }

    fn pick(&mut self, target: &str, parent: bool, session: &mut Session, view: &dyn View) {
        // Toggled against the state on the screen, which is the one a line
        // runs from -- in the middle of a walk through the history too.
        let filter = toggle(session.state.filter.clone(), target, parent);
        // Run as a line rather than set directly, so that it is a frame in
        // the history like any other filter, and saved.
        let line = match filter {
            Some(filter) => format!("filter {filter}"),
            None => "filter".to_owned(),
        };
        session.handle_input(&line, view);
    }
}

/// `target == "name"`, `"name" == target` or `target >>> "name"`: the target
/// it names and how, if it is one of those.
///
/// `"name" >>> target` is not one: it asks for the targets `name` starts with,
/// not the ones starting with it.
fn target_of(predicate: &Predicate) -> Option<(Symbol, &str)> {
    let Predicate::Binary(lhs, op, rhs) = predicate else {
        return None;
    };
    match (&**lhs, op, &**rhs) {
        (
            Predicate::Atom(Atom::Column(Column::Target)),
            Symbol::EqEq | Symbol::StartsWith,
            Predicate::Atom(Atom::String(s)),
        )
        | (
            Predicate::Atom(Atom::String(s)),
            Symbol::EqEq,
            Predicate::Atom(Atom::Column(Column::Target)),
        ) => Some((op.clone(), s)),
        _ => None,
    }
}

/// The targets a predicate ORs together, if that is all it does:
/// `target == a | target >>> b`, or a single `target == a`.
fn target_disjunction(predicate: &Predicate) -> Option<Vec<(Symbol, &str)>> {
    match predicate {
        Predicate::Binary(lhs, Symbol::Or, rhs) => {
            let mut targets = target_disjunction(lhs)?;
            targets.extend(target_disjunction(rhs)?);
            Some(targets)
        }
        _ => Some(vec![target_of(predicate)?]),
    }
}

/// The parts of the filter's top-level conjunction: `a & (b & c)` is `a`,
/// `b` and `c`.
fn conjuncts(predicate: &Predicate) -> Vec<&Predicate> {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            let mut parts = conjuncts(lhs);
            parts.extend(conjuncts(rhs));
            parts
        }
        _ => vec![predicate],
    }
}

/// The targets the filter holds the events to: every target in a disjunction
/// of targets in the top-level conjunction, whether it asks for the target or
/// for everything starting with it.
///
/// Only there, since that is the only place a target is sure to narrow the
/// table to itself -- `level == warn | target == a` shows the events of every
/// target, and `!(target == a)` the events of all but one.
fn filtered_targets(filter: &Predicate) -> Vec<String> {
    conjuncts(filter)
        .into_iter()
        .filter_map(target_disjunction)
        .flatten()
        .map(|(_, t)| t.to_owned())
        .collect()
}

/// `target == "name"`, or `target >>> "name"`.
fn target_is(op: Symbol, target: &str) -> Predicate {
    Predicate::Binary(
        Box::new(Predicate::Atom(Atom::Column(Column::Target))),
        op,
        Box::new(Predicate::Atom(Atom::String(target.to_owned()))),
    )
}

/// Whether `target` is a module inside `parent`, however deep.
///
/// A module at a time rather than by the text: `app::dbx` starts with
/// `app::db` and is not inside it.
fn is_inside(target: &str, parent: &str) -> bool {
    target
        .strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with("::"))
}

/// The filter with `target` put into it, or taken out of it if it is there
/// already.
///
/// Taken out of every disjunction of targets in the top-level conjunction, and
/// a disjunction left with nothing in it goes altogether. Put into the first
/// of them, so that the targets picked are ORed together -- or, where there is
/// none, ANDed onto the end of the filter as a disjunction of its own.
///
/// A `parent` -- a target with others listed inside it -- goes in as
/// `target >>> "name"`, to take them all in, and takes out the targets inside
/// it the filter held, since they are in it already. Taken out, it is taken
/// out like any other. Put in, parent or not, it takes out the modules above
/// it.
///
/// Everything else in the filter is left as it was written.
fn toggle(filter: Option<Predicate>, target: &str, parent: bool) -> Option<Predicate> {
    let op = match parent {
        true => Symbol::StartsWith,
        false => Symbol::EqEq,
    };
    let Some(filter) = filter else {
        return Some(target_is(op, target));
    };
    if filtered_targets(&filter).iter().any(|t| t == target) {
        return remove(filter, &|t| t == target);
    }

    // A module above it would take it in along with everything else in the
    // module, so it goes: the pick is for this target, not its neighbours.
    let filter = remove(filter, &|t| {
        is_inside(target, t) || (parent && is_inside(t, target))
    });
    let Some(filter) = filter else {
        return Some(target_is(op, target));
    };
    let mut added = false;
    let filter = add(filter, &op, target, &mut added);
    Some(match added {
        true => filter,
        false => Predicate::Binary(
            Box::new(filter),
            Symbol::And,
            Box::new(target_is(op, target)),
        ),
    })
}

/// A disjunction of targets rebuilt from its targets, ORed left to right as
/// the parser reads a chain of them; `None` for no targets at all.
fn disjunction(targets: &[(Symbol, &str)]) -> Option<Predicate> {
    targets
        .iter()
        .map(|(op, t)| target_is(op.clone(), t))
        .reduce(|lhs, rhs| Predicate::Binary(Box::new(lhs), Symbol::Or, Box::new(rhs)))
}

/// The targets `taken` picks out of each disjunction of targets in the
/// conjunction; `None` where nothing is left.
fn remove(predicate: Predicate, taken: &dyn Fn(&str) -> bool) -> Option<Predicate> {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            match (remove(*lhs, taken), remove(*rhs, taken)) {
                (Some(lhs), Some(rhs)) => {
                    Some(Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs)))
                }
                (one, None) | (None, one) => one,
            }
        }
        predicate => match target_disjunction(&predicate) {
            Some(targets) if targets.iter().any(|(_, t)| taken(t)) => {
                let kept: Vec<(Symbol, &str)> =
                    targets.into_iter().filter(|(_, t)| !taken(t)).collect();
                disjunction(&kept)
            }
            _ => Some(predicate),
        },
    }
}

/// `target` ORed onto the first disjunction of targets in the conjunction,
/// with `added` set if there was one.
fn add(predicate: Predicate, op: &Symbol, target: &str, added: &mut bool) -> Predicate {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            let lhs = add(*lhs, op, target, added);
            let rhs = add(*rhs, op, target, added);
            Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs))
        }
        predicate if !*added && target_disjunction(&predicate).is_some() => {
            *added = true;
            Predicate::Binary(
                Box::new(predicate),
                Symbol::Or,
                Box::new(target_is(op.clone(), target)),
            )
        }
        predicate => predicate,
    }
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
        session::{Key, KeyPress, Selection, SidebarOverflow, ViewState},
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

    /// A predicate as a line reads it.
    fn predicate(input: &str) -> Predicate {
        Predicate::parse(&parse_args(input).unwrap()).unwrap()
    }

    /// The filter `toggle` leaves, written back out as a line.
    fn toggled(filter: &str, target: &str) -> String {
        toggled_as(filter, target, false)
    }

    /// The filter `toggle` leaves for a target with others inside it.
    fn toggled_parent(filter: &str, target: &str) -> String {
        toggled_as(filter, target, true)
    }

    fn toggled_as(filter: &str, target: &str, parent: bool) -> String {
        let filter = (!filter.is_empty()).then(|| predicate(filter));
        toggle(filter, target, parent).map_or(String::new(), |p| p.to_string())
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
    fn a_module_takes_out_everything_inside_it_however_deep() {
        assert_eq!(toggled_parent("", "a"), r#"target >>> "a""#);
        assert_eq!(
            toggled_parent(r#"target == "a::b::c" | target == "d""#, "a"),
            r#"(target == "d") | (target >>> "a")"#
        );
        // A module picked before is inside it like a target.
        assert_eq!(
            toggled_parent(r#"target >>> "a::b""#, "a"),
            r#"target >>> "a""#
        );
        // A disjunction left empty goes, and the prefix is ANDed on in its
        // place.
        assert_eq!(
            toggled_parent(r#"level & target == "a::b""#, "a"),
            r#"level & (target >>> "a")"#
        );
        assert_eq!(toggled_parent(r#"target >>> "a""#, "a"), "");
        // A target the filter asks for by name is taken out by name, even
        // where it is now a module with others inside it.
        assert_eq!(toggled_parent(r#"target == "a""#, "a"), "");
    }

    #[test]
    fn a_target_takes_out_the_modules_above_it() {
        assert_eq!(
            toggled(r#"target >>> "a" | target == "d""#, "a::b"),
            r#"(target == "d") | (target == "a::b")"#
        );
        // However far up, and by name as well as by prefix.
        assert_eq!(
            toggled(r#"target == "a" | target >>> "a::b""#, "a::b::c"),
            r#"target == "a::b::c""#
        );
        assert_eq!(
            toggled_parent(r#"target >>> "a""#, "a::b"),
            r#"target >>> "a::b""#
        );
        // A module only by the text is not above it: `a::bx` is beside
        // `a::b`, and stays.
        assert_eq!(
            toggled(r#"target >>> "a::bx""#, "a::b"),
            r#"(target >>> "a::bx") | (target == "a::b")"#
        );
        // Left with no targets at all, the rest of the filter stays.
        assert_eq!(
            toggled(r#"level & target >>> "a""#, "a::b"),
            r#"level & (target == "a::b")"#
        );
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
    fn a_target_is_ored_with_the_targets_already_in_the_filter() {
        assert_eq!(toggled("", "a"), r#"target == "a""#);
        assert_eq!(
            toggled(r#"target == "a""#, "b"),
            r#"(target == "a") | (target == "b")"#
        );
        // And ANDed onto the rest of the filter, which is left as it was.
        assert_eq!(
            toggled("level == 3", "a"),
            r#"(level == 3) & (target == "a")"#
        );
        assert_eq!(
            toggled(r#"level & target == "a" & message"#, "b"),
            r#"(level & ((target == "a") | (target == "b"))) & message"#
        );
    }

    #[test]
    fn a_target_is_taken_out_where_it_is_and_nothing_else_is_touched() {
        assert_eq!(toggled(r#"target == "a""#, "a"), "");
        assert_eq!(
            toggled(r#"target == "a" | target == "b" | target == "c""#, "b"),
            r#"(target == "a") | (target == "c")"#
        );
        // The last target in a disjunction takes the disjunction with it, and
        // leaves the rest of the conjunction.
        assert_eq!(toggled(r#"level & target == "a""#, "a"), "level");
        assert_eq!(
            toggled(r#"level & (target == "a" & message)"#, "a"),
            "level & message"
        );
        // A target outside the top-level conjunction is not one the filter
        // holds the events to, so toggling it adds it rather than taking the
        // other out.
        assert_eq!(
            toggled(r#"level | target == "a""#, "a"),
            r#"(level | (target == "a")) & (target == "a")"#
        );
    }

    #[test]
    fn a_toggled_filter_reads_back_as_itself() {
        // It is run as a line, so what it writes has to parse to the filter it
        // was written from -- a target with a quote in it included.
        for target in ["a", "app::db", "it's", "a b"] {
            for parent in [false, true] {
                let filter = toggle(Some(predicate("level")), target, parent).unwrap();
                assert_eq!(predicate(&filter.to_string()), filter, "{target}");
            }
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
