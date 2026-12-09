use std::{
    collections::{BTreeSet, HashMap, HashSet},
    ops::Range,
};

use crate::{
    cmd::args::shown,
    data::model::Model,
    session::{
        History, Key, KeyPress, Scroll, Selection, Session, SidebarController, SidebarOverflow,
        State, View,
    },
};

/// What a [`TreeSidebar`] lists, and what picking a line of it does: the part
/// of a side bar of paths which is the command's own.
pub trait TreeSource: Send {
    /// What goes between one level of a path and the next: `::` for a module
    /// path. `None` for a flat list, whose paths are each a root of their own
    /// whatever is in them.
    fn separator(&self) -> Option<&str>;

    /// The command which opened the side bar; see
    /// [`SidebarController::command`].
    fn command(&self) -> &'static str;

    fn title(&self) -> String;

    /// What the panel says with nothing in it, in place of an empty panel.
    fn empty(&self) -> String;

    /// The paths to draw, in the order they are drawn, each module after the
    /// one it is in; see [`with_ancestors`]. Taken on every refresh of the
    /// side bar; see [`SidebarController::refresh`].
    fn paths(
        &mut self,
        model: &Model,
        history: &History,
        newest: &State,
        shown: &State,
    ) -> Vec<String>;

    /// Whether `path` is drawn marked; see [`SidebarController::marked`].
    fn is_marked(&self, path: &str) -> bool;

    /// Enter or space on `path`. `parent` says whether any other path listed
    /// is inside it, whether or not that is shown.
    fn pick(&mut self, path: &str, parent: bool, session: &mut Session, view: &dyn View);

    /// Whether the paths are spans', which the spans view keeps its own tree
    /// in step with; see [`SidebarController::span_fold`].
    fn lists_spans(&self) -> bool {
        false
    }

    /// What is drawn for `path`, whose last level is `last`, and the
    /// characters of it in bold. The last level as it is, by default.
    fn label(&self, _path: &str, last: &str) -> (String, Vec<Range<usize>>) {
        (shown(last), Vec::new())
    }
}

/// Which paths of a tree are collapsed and which one is selected: what a side
/// bar of spans and the spans view hand each other to stay in step while both
/// are shown. A span's path is made of ids, so is its own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fold {
    pub collapsed: HashSet<String>,
    pub selected: Option<String>,
}

/// `path` and then each level above it, nearest first: where a selection
/// goes in a tree which does not show `path` itself.
pub fn and_above<'a>(path: &'a str, separator: &'a str) -> impl Iterator<Item = &'a str> {
    std::iter::successors(Some(path), move |p| Some(p.rsplit_once(separator)?.0))
}

/// Whether `path` is inside `parent`, however deep, but not `parent` itself.
///
/// A level at a time rather than by the text: `app::dbx` starts with
/// `app::db` and is not inside it.
pub fn is_inside(path: &str, parent: &str, separator: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with(separator))
}

/// A side bar which draws paths as a tree, one to a line, and moves a
/// selection through them.
///
/// Left collapses the selected path and right expands it again, a level at a
/// time. It opens fully expanded, and forgets what was collapsed as it closes:
/// each opening is a new side bar.
pub struct TreeSidebar<S> {
    source: S,
    /// Every path listed, as of the last refresh, shown or not.
    all: Vec<String>,
    /// The index into `all` of the path each is directly inside, if that is
    /// listed.
    all_parents: Vec<Option<usize>>,
    /// Whether each of `all` has others inside it.
    all_children: Vec<bool>,
    /// The paths collapsed, by path rather than by index so that it holds as
    /// the list changes under it. A path in it with nothing inside it -- the
    /// ones under it have gone -- is drawn as a leaf, and ignored.
    collapsed: HashSet<String>,
    /// The paths shown: those in `all` with nothing collapsed above them.
    paths: Vec<String>,
    /// Whether each of `paths` has others inside it, shown or not.
    parent: Vec<bool>,
    /// The line drawn for each of `paths`: the tree in front of it, the name it
    /// is shown by, and the mark after it of a path collapsed.
    lines: Vec<(String, String, &'static str)>,
    /// The characters of each of `lines`' names drawn in bold.
    bold: Vec<Vec<Range<usize>>>,
    /// The index into `paths` the keys are on.
    ///
    /// Kept beside the path it is on, so that a path arriving in front of it
    /// moves the index rather than the selection.
    selected: usize,
    selected_path: Option<String>,
}

impl<S: TreeSource> TreeSidebar<S> {
    pub fn new(source: S) -> Self {
        TreeSidebar {
            source,
            all: Vec::new(),
            all_parents: Vec::new(),
            all_children: Vec::new(),
            collapsed: HashSet::new(),
            paths: Vec::new(),
            parent: Vec::new(),
            lines: Vec::new(),
            bold: Vec::new(),
            selected: 0,
            selected_path: None,
        }
    }

    fn select(&mut self, index: usize, view: &dyn View) {
        self.selected = index;
        self.selected_path = self.paths.get(index).cloned();
        // Over the name and not the tree in front of it, which is not what
        // is picked.
        view.set_sidebar_selection(self.lines.get(index).map(|(tree, name, _)| {
            let start = tree.chars().count();
            Selection {
                line: index,
                columns: start..start + name.chars().count(),
            }
        }));
    }

    /// Work out what is shown from `all` and `collapsed`, and put the
    /// selection back on the path it was on.
    fn layout(&mut self, view: &dyn View) {
        let separator = self.source.separator();
        let has_children = &self.all_children;
        // In order, so a parent is settled before what is inside it.
        let mut hidden = vec![false; self.all.len()];
        for i in 0..self.all.len() {
            if let Some(p) = self.all_parents[i] {
                hidden[i] = hidden[p] || self.collapsed.contains(&self.all[p]);
            }
        }
        let shown: Vec<usize> = (0..self.all.len()).filter(|&i| !hidden[i]).collect();
        self.paths = shown.iter().map(|&i| self.all[i].clone()).collect();
        self.parent = shown.iter().map(|&i| has_children[i]).collect();
        let marks =
            shown.iter().map(
                |&i| match has_children[i] && self.collapsed.contains(&self.all[i]) {
                    true => " ▸",
                    false => "",
                },
            );
        let (lines, bold) = lines(&self.paths, &parents(&self.paths, separator), separator)
            .into_iter()
            .zip(&self.paths)
            .zip(marks)
            .map(|(((tree, last), path), mark)| {
                let (name, bold) = self.source.label(path, last);
                ((tree, name, mark), bold)
            })
            .unzip();
        self.lines = lines;
        self.bold = bold;

        let index = self
            .selected_path
            .as_ref()
            .and_then(|path| self.paths.iter().position(|p| p == path))
            .unwrap_or_else(|| self.selected.min(self.paths.len().saturating_sub(1)));
        self.select(index, view);
    }

    /// Show what is directly inside the selected path, and no deeper: what is
    /// inside those stays collapsed, to be opened a level at a time. A path
    /// shown already is left as it is.
    ///
    /// Spans are the exception: the spans view opens a span and nothing else,
    /// leaving those inside it as they were, and the side bar of them has to
    /// open the same to stay in step with it.
    fn expand(&mut self, view: &dyn View) {
        let Some(path) = self.paths.get(self.selected) else {
            return;
        };
        if !self.collapsed.remove(path) {
            return;
        }
        if self.source.lists_spans() {
            return self.layout(view);
        }
        let Some(index) = self.all.iter().position(|p| p == path) else {
            return;
        };
        for child in 0..self.all.len() {
            if self.all_parents[child] == Some(index) && self.all_children[child] {
                self.collapsed.insert(self.all[child].clone());
            }
        }
        self.layout(view);
    }

    /// Hide everything inside the selected path. A leaf has nothing to hide,
    /// and is not marked as though it had.
    fn collapse(&mut self, view: &dyn View) {
        if self.parent.get(self.selected) != Some(&true) {
            return;
        }
        self.collapsed.insert(self.paths[self.selected].clone());
        self.layout(view);
    }
}

impl<S: TreeSource> SidebarController for TreeSidebar<S> {
    fn command(&self) -> &'static str {
        self.source.command()
    }

    fn refresh(
        &mut self,
        model: &Model,
        history: &History,
        newest: &State,
        shown: &State,
        view: &dyn View,
    ) {
        self.all = self.source.paths(model, history, newest, shown);
        self.all_parents = parents(&self.all, self.source.separator());
        self.all_children = vec![false; self.all.len()];
        for &p in self.all_parents.iter().flatten() {
            self.all_children[p] = true;
        }
        self.layout(view);
    }

    /// One path to a line, so a long one is cut short rather than wrapped
    /// into what would read as a second path -- and the tree in front of it
    /// is kept in line with the rest.
    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Truncate
    }

    /// A list to pick from, so the keys go to it as it opens.
    fn takes_focus(&self) -> bool {
        true
    }

    /// The parts of the names the source asked for, after the tree in front
    /// of them.
    fn bold(&self) -> Vec<(usize, Range<usize>)> {
        self.lines
            .iter()
            .zip(&self.bold)
            .enumerate()
            .flat_map(|(i, ((tree, _, _), bold))| {
                let start = tree.chars().count();
                bold.iter()
                    .map(move |r| (i, start + r.start..start + r.end))
            })
            .collect()
    }

    fn marked(&self) -> Vec<usize> {
        self.paths
            .iter()
            .enumerate()
            .filter(|(_, p)| self.source.is_marked(p))
            .map(|(i, _)| i)
            .collect()
    }

    fn title(&self) -> String {
        self.source.title()
    }

    fn display(&self) -> String {
        match self.lines.is_empty() {
            false => self
                .lines
                .iter()
                .map(|(tree, name, mark)| format!("{tree}{name}{mark}"))
                .collect::<Vec<_>>()
                .join("\n"),
            true => self.source.empty(),
        }
    }

    fn on_press(&mut self, key: KeyPress, session: &mut Session, view: &dyn View) {
        match key.key {
            Key::Left => self.collapse(view),
            Key::Right => self.expand(view),
            Key::Enter | Key::Char(' ') => {
                let Some(path) = self.paths.get(self.selected) else {
                    return;
                };
                self.source
                    .pick(path, self.parent[self.selected], session, view);
            }
            // Both ends stop rather than wrap round.
            key => {
                if let Some(by) = Scroll::from_key(key) {
                    let page = view.sidebar_height();
                    self.select(by.step(self.selected, self.paths.len(), |i| i, page), view)
                }
            }
        }
    }

    fn span_fold(&self) -> Option<Fold> {
        self.source.lists_spans().then(|| Fold {
            collapsed: self.collapsed.clone(),
            selected: self.selected_path.clone(),
        })
    }

    /// The selection goes to the nearest level above the path where the path
    /// itself is not listed -- one a prefix leaves out.
    fn set_span_fold(&mut self, fold: &Fold, view: &dyn View) {
        if !self.source.lists_spans() {
            return;
        }
        self.collapsed = fold.collapsed.clone();
        self.layout(view);
        let separator = self.source.separator().unwrap_or_default();
        let index = fold.selected.as_deref().and_then(|selected| {
            and_above(selected, separator).find_map(|p| self.paths.iter().position(|q| q == p))
        });
        if let Some(index) = index {
            self.select(index, view);
        }
    }
}

/// Every path, and every path above one: `a::b::c` lists `a` and `a::b` too,
/// whether or not either is one of `paths`, so that the tree has somewhere to
/// hang each path from.
///
/// Ordered a level at a time, so that each is followed by the paths inside
/// it: ordered by the whole text, `a-b` would fall between `a` and `a::c`.
pub fn with_ancestors(paths: &[String], separator: &str) -> Vec<String> {
    let mut listed = BTreeSet::new();
    for path in paths {
        let levels: Vec<&str> = path.split(separator).collect();
        for n in 1..=levels.len() {
            listed.insert(levels[..n].to_vec());
        }
    }
    listed.into_iter().map(|l| l.join(separator)).collect()
}

/// For each of `paths`, the index of the one it is directly inside, if that
/// is listed -- never, with no separator.
///
/// `paths` are in the order [`TreeSource::paths`] gives them, so a parent is
/// in front of what is inside it. A path whose parent is not listed -- one of
/// several a prefix leaves at the top -- is a root of its own. Were only some
/// of the levels above a path listed, it would be hung from nothing rather
/// than from the nearest; [`with_ancestors`] lists all of them.
fn parents(paths: &[String], separator: Option<&str>) -> Vec<Option<usize>> {
    // The last index each path was seen at so far, as a parent listed twice
    // is the nearer of the two.
    let mut seen: HashMap<&str, usize> = HashMap::new();
    paths
        .iter()
        .enumerate()
        .map(|(i, path)| {
            let parent = separator
                .and_then(|s| path.rsplit_once(s))
                .and_then(|(parent, _)| seen.get(parent).copied());
            seen.insert(path, i);
            parent
        })
        .collect()
}

/// The branch drawn in front of a line of a tree, to the node it is for.
pub(crate) fn branch(last: bool) -> &'static str {
    match last {
        true => "└─ ",
        false => "├─ ",
    }
}

/// The rail drawn, past what is inside a node, for the level of that node: a
/// line down when more is to come below it.
pub(crate) fn rail(last: bool) -> &'static str {
    match last {
        true => "   ",
        false => "│  ",
    }
}

/// The line drawn for each of `paths`: the tree in front of it, and the
/// level it is shown by -- its last, since the levels above it are the lines
/// it hangs from, or the whole of it for a root.
fn lines<'a>(
    paths: &'a [String],
    parents: &[Option<usize>],
    separator: Option<&str>,
) -> Vec<(String, &'a str)> {
    // The last of its parent's children, which the lines down its side stop
    // at.
    let mut last = vec![false; paths.len()];
    let mut later = HashSet::new();
    for i in (0..paths.len()).rev() {
        last[i] = later.insert(parents[i]);
    }

    // The rails drawn in front of what is inside each path: a line down for
    // each level above it with more to come below. A root has no line of its
    // own to carry on.
    let mut inside: Vec<String> = Vec::with_capacity(paths.len());
    (0..paths.len())
        .map(|i| {
            let Some(parent) = parents[i] else {
                inside.push(String::new());
                return (String::new(), paths[i].as_str());
            };
            let tree = format!("{}{}", inside[parent], branch(last[i]));
            inside.push(format!("{}{}", inside[parent], rail(last[i])));
            // A path has a parent only by a separator, so there is one.
            let separator = separator.map_or(0, str::len);
            let name = &paths[i][paths[parent].len() + separator..];
            (tree, name)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{input::InputSource, session::Blind};

    /// The paths picked, and whether each was picked as a parent.
    type Picked = Arc<Mutex<Vec<(String, bool)>>>;

    /// A source of fixed paths, which records what is picked.
    struct Fixed {
        paths: Vec<String>,
        separator: Option<&'static str>,
        picked: Picked,
        /// Whether it says it lists spans.
        spans: bool,
    }

    impl TreeSource for Fixed {
        fn separator(&self) -> Option<&str> {
            self.separator
        }

        fn command(&self) -> &'static str {
            "fixed"
        }

        fn title(&self) -> String {
            "Fixed".to_owned()
        }

        fn empty(&self) -> String {
            "Nothing.".to_owned()
        }

        fn paths(&mut self, _: &Model, _: &History, _: &State, _: &State) -> Vec<String> {
            self.paths.clone()
        }

        fn is_marked(&self, _path: &str) -> bool {
            false
        }

        fn pick(&mut self, path: &str, parent: bool, _: &mut Session, _: &dyn View) {
            self.picked.lock().unwrap().push((path.to_owned(), parent));
        }

        fn lists_spans(&self) -> bool {
            self.spans
        }
    }

    /// A session showing a tree of `paths`, and what is picked from it.
    fn opened(paths: &[&str]) -> (Session, Blind, Picked) {
        opened_split(paths, Some("::"))
    }

    /// The same, split at `separator`, or not at all.
    fn opened_split(paths: &[&str], separator: Option<&'static str>) -> (Session, Blind, Picked) {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        let picked = Arc::default();
        let source = Fixed {
            paths: strings(paths),
            separator,
            picked: Arc::clone(&picked),
            spans: false,
        };
        session.show_sidebar(Box::new(TreeSidebar::new(source)), &view);
        (session, view, picked)
    }

    /// The line the selection is on, and the text it covers.
    fn selected(session: &Session, view: &Blind) -> (usize, String) {
        let selection = view.0.borrow().clone().expect("a selection");
        let line = session
            .sidebar_text()
            .lines()
            .nth(selection.line)
            .unwrap()
            .to_owned();
        let text = line
            .chars()
            .skip(selection.columns.start)
            .take(selection.columns.len())
            .collect();
        (selection.line, text)
    }

    const TREE: &[&str] = &["a", "a::b", "a::b::c", "a::b::c::d", "a::e", "f"];

    fn strings(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|p| p.to_string()).collect()
    }

    fn drawn(paths: &[&str], separator: &str) -> Vec<String> {
        drawn_split(paths, Some(separator))
    }

    fn drawn_split(paths: &[&str], separator: Option<&str>) -> Vec<String> {
        let paths = strings(paths);
        lines(&paths, &parents(&paths, separator), separator)
            .into_iter()
            .map(|(tree, name)| format!("{tree}{name}"))
            .collect()
    }

    #[test]
    fn a_tree_is_drawn_from_whatever_levels_are_listed() {
        // A path whose parent is not listed hangs from nothing, and is shown
        // whole.
        assert_eq!(drawn(&[], "::"), Vec::<String>::new());
        assert_eq!(drawn(&["a::b", "c"], "::"), ["a::b", "c"]);
        // A rail is kept for each level above with more to come, however
        // deep, and dropped for one which has nothing more.
        assert_eq!(
            drawn(
                &["a", "a::b", "a::b::c", "a::b::c::d", "a::b::e", "a::f"],
                "::"
            ),
            ["a", "├─ b", "│  ├─ c", "│  │  └─ d", "│  └─ e", "└─ f"]
        );
        assert_eq!(
            drawn(&["a", "a::b", "a::b::c", "a::b::c::d"], "::"),
            ["a", "└─ b", "   └─ c", "      └─ d"]
        );
    }

    #[test]
    fn a_tree_is_split_at_its_own_separator() {
        // `a::b` is one level under `/`, and the name is cut after a
        // separator of any length.
        assert_eq!(drawn(&["a::b", "a::b/c"], "/"), ["a::b", "└─ c"]);
        assert_eq!(
            with_ancestors(&strings(&["x/y/z"]), "/"),
            ["x", "x/y", "x/y/z"]
        );
    }

    #[test]
    fn the_levels_above_a_path_are_listed_in_front_of_it_once() {
        // `a-b` sorts before `a::c` by its text, but is not inside `a`, so it
        // follows everything which is.
        assert_eq!(
            with_ancestors(&strings(&["a::c::d", "a-b", "a::c", "a::e"]), "::"),
            ["a", "a::c", "a::c::d", "a::e", "a-b"]
        );
    }

    #[test]
    fn left_collapses_the_selected_path_and_marks_it() {
        let (mut session, view, _) = opened(TREE);
        session.press_key(Key::Down, &view);
        session.press_key(Key::Left, &view);
        assert_eq!(session.sidebar_text(), "a\n├─ b ▸\n└─ e\nf");
        // The selection stays on it, and over its name but not the mark.
        assert_eq!(selected(&session, &view), (1, "b".to_owned()));
        // And the keys move through what is shown.
        session.press_key(Key::Down, &view);
        assert_eq!(selected(&session, &view), (2, "e".to_owned()));
    }

    #[test]
    fn home_end_and_the_page_keys_move_the_selection_and_stop_at_either_end() {
        // A view with no side panel has no height to page by, so a page is
        // one line rather than none.
        let (mut session, view, _) = opened(TREE);
        session.press_key(Key::End, &view);
        assert_eq!(selected(&session, &view), (5, "f".to_owned()));
        session.press_key(Key::PageDown, &view);
        assert_eq!(selected(&session, &view), (5, "f".to_owned()));
        session.press_key(Key::PageUp, &view);
        assert_eq!(selected(&session, &view), (4, "e".to_owned()));
        session.press_key(Key::Home, &view);
        assert_eq!(selected(&session, &view), (0, "a".to_owned()));
    }

    #[test]
    fn left_and_right_do_nothing_on_a_leaf() {
        let (mut session, view, _) = opened(TREE);
        let expanded = session.sidebar_text();
        session.press_key(Key::Up, &view);
        for _ in 0..4 {
            session.press_key(Key::Down, &view);
        }
        assert_eq!(selected(&session, &view), (4, "e".to_owned()));
        session.press_key(Key::Left, &view);
        assert_eq!(session.sidebar_text(), expanded);
        session.press_key(Key::Right, &view);
        assert_eq!(session.sidebar_text(), expanded);
        assert_eq!(selected(&session, &view), (4, "e".to_owned()));
    }

    #[test]
    fn right_expands_a_collapsed_path_one_level_deep() {
        let (mut session, view, _) = opened(TREE);
        // Collapsing the whole of `a` hides `c` with the rest, collapsed or
        // not.
        session.press_key(Key::Left, &view);
        assert_eq!(session.sidebar_text(), "a ▸\nf");
        // Opened again, what is inside it comes back collapsed, to be opened
        // a level at a time -- `e` has nothing inside it, so is not.
        session.press_key(Key::Right, &view);
        assert_eq!(session.sidebar_text(), "a\n├─ b ▸\n└─ e\nf");
        assert_eq!(selected(&session, &view), (0, "a".to_owned()));
        session.press_key(Key::Down, &view);
        session.press_key(Key::Right, &view);
        assert_eq!(session.sidebar_text(), "a\n├─ b\n│  └─ c ▸\n└─ e\nf");
        // A path shown already is left as it is: right does not open what is
        // collapsed below it.
        session.press_key(Key::Up, &view);
        session.press_key(Key::Right, &view);
        assert_eq!(session.sidebar_text(), "a\n├─ b\n│  └─ c ▸\n└─ e\nf");
    }

    #[test]
    fn a_collapsed_path_is_still_picked_as_a_parent() {
        // What is inside it is hidden, not gone.
        let (mut session, view, picked) = opened(TREE);
        session.press_key(Key::Left, &view);
        session.press_key(Key::Enter, &view);
        session.press_key(Key::Down, &view);
        session.press_key(Key::Enter, &view);
        assert_eq!(
            *picked.lock().unwrap(),
            [("a".to_owned(), true), ("f".to_owned(), false)]
        );
    }

    #[test]
    fn a_new_side_bar_opens_fully_expanded() {
        let (mut session, view, _) = opened(TREE);
        let expanded = session.sidebar_text();
        session.press_key(Key::Left, &view);
        let source = Fixed {
            paths: strings(TREE),
            separator: Some("::"),
            picked: Arc::default(),
            spans: false,
        };
        session.show_sidebar(Box::new(TreeSidebar::new(source)), &view);
        assert_eq!(session.sidebar_text(), expanded);
    }

    #[test]
    fn with_no_separator_every_path_is_a_leaf_at_the_top() {
        // A thread named `a::b` is no thread inside `a`: a flat list is drawn
        // whole, one to a line, whatever is in the text.
        assert_eq!(
            drawn_split(&["a", "a::b", "a/c"], None),
            ["a", "a::b", "a/c"]
        );
        let (mut session, view, picked) = opened_split(&["a", "a::b"], None);
        session.press_key(Key::Left, &view);
        assert_eq!(session.sidebar_text(), "a\na::b");
        session.press_key(Key::Enter, &view);
        assert_eq!(*picked.lock().unwrap(), [("a".to_owned(), false)]);
    }

    /// A side bar of `TREE` which says it lists spans, as `navigate spans`'s
    /// does.
    fn spans_opened() -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        let source = Fixed {
            paths: strings(TREE),
            separator: Some("::"),
            picked: Arc::default(),
            spans: true,
        };
        session.show_sidebar(Box::new(TreeSidebar::new(source)), &view);
        (session, view)
    }

    fn fold(collapsed: &[&str], selected: Option<&str>) -> Fold {
        Fold {
            collapsed: collapsed.iter().map(|p| p.to_string()).collect(),
            selected: selected.map(str::to_owned),
        }
    }

    #[test]
    fn a_side_bar_of_spans_hands_over_and_takes_what_is_collapsed_and_selected() {
        let (mut session, view) = spans_opened();
        session.press_key(Key::Down, &view);
        session.press_key(Key::Left, &view);
        assert_eq!(
            session.sidebar_span_fold(),
            Some(fold(&["a::b"], Some("a::b")))
        );

        session.set_sidebar_span_fold(&fold(&["a"], Some("f")), &view);
        assert_eq!(session.sidebar_text(), "a ▸\nf");
        assert_eq!(selected(&session, &view), (1, "f".to_owned()));
    }

    #[test]
    fn a_side_bar_of_spans_opens_a_span_as_it_was() {
        // Leaving what is inside it open, as the spans view does: the two
        // have to open a span the same to stay in step.
        let (mut session, view) = spans_opened();
        let expanded = session.sidebar_text();
        session.press_key(Key::Left, &view);
        session.press_key(Key::Right, &view);
        assert_eq!(session.sidebar_text(), expanded);
    }

    #[test]
    fn a_path_a_side_bar_of_spans_does_not_list_selects_the_nearest_level_above_it() {
        // A prefix leaves spans out of the side bar which the spans view can
        // still select.
        let (mut session, view) = spans_opened();
        session.set_sidebar_span_fold(&fold(&["a::b"], Some("a::b::c::z")), &view);
        assert_eq!(selected(&session, &view), (1, "b".to_owned()));
    }

    #[test]
    fn any_other_tree_keeps_to_itself() {
        // Files and targets have nothing to do with the spans view.
        let (mut session, view, _) = opened(TREE);
        assert_eq!(session.sidebar_span_fold(), None);
        let before = session.sidebar_text();
        session.set_sidebar_span_fold(&fold(&["a"], Some("f")), &view);
        assert_eq!(session.sidebar_text(), before);
        assert_eq!(selected(&session, &view), (0, "a".to_owned()));
    }
}
