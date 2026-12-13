//! The spans view's tree: which spans are on show in the column down the left
//! of the main panel, and walking it with the arrows.

use std::{borrow::Cow, collections::HashSet, ops::Range};

use crate::{
    cmd::{
        filter_line,
        predicate::{Atom, Predicate},
    },
    data::{
        display::{ROOT_PATH, SpanNode, Tree},
        model::{EventId, SPAN_SEPARATOR, SpanId},
    },
    session::{
        CurrentSelection, Scroll,
        tree::{self, Fold, and_above},
    },
};

use super::wrap::{kept, truncate};

/// The most the tree column is ever given, in characters: the tree in front
/// of a name, the name, and the mark after it. A deep tree of long names would
/// otherwise push every other column off the panel.
pub(super) const TREE_WIDTH: u16 = 32;

/// How many levels of spans are on show at once. A span at the last of them
/// opens to its events and no further; opening it again moves the window down
/// a level to show its spans, which keeps the tree in front of the names from
/// eating the column.
const LEVELS: usize = 3;

/// Drawn after a span with something inside it which is not on show.
const COLLAPSED: &str = " ▸";

/// Drawn after a span whose spans are on show but whose events are not.
const EXPANDED: &str = " ▾";

/// How much of what is inside a span is on show.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Opening {
    /// Nothing.
    Collapsed,
    /// The spans inside it, but not its own events: what a span opens to
    /// unless the user asks for more.
    Spans,
    /// The spans inside it and its own events too.
    Full,
}

/// One of the rows of a span's table, for the selection to be kept by.
#[derive(Debug, Clone, Copy, PartialEq)]
enum SpanRow {
    /// By event, so that it holds as a filter takes out the rows around it.
    Event(EventId),
    /// A histogram's row, which is no event, by its position.
    Histogram(usize),
}

impl SpanRow {
    fn new(node: &SpanNode, row: usize) -> SpanRow {
        let event = node.events.ids.get(row).copied();
        event.map_or(SpanRow::Histogram(row), SpanRow::Event)
    }
}

/// What of the spans tree is open and which span is selected.
///
/// Kept by span rather than by line, so that it holds as the tree is rendered
/// again -- a reload, a filter, the window moving -- and lines arrive in front
/// of the selection. The window itself is not here: it is the filter's, so
/// that the events are held to it too; see [`Predicate::span_window`].
#[derive(Debug, Default)]
pub(super) struct SpanNav {
    /// The paths of the spans the user has collapsed. A span with nothing
    /// inside it is never put here, so is never marked as though it had.
    ///
    /// By path, which is as much the span's own as its id, since it is made
    /// of ids: it is what the side bar of spans keeps them by, so that the
    /// two can be kept in step; see [`Fold`].
    collapsed: HashSet<String>,
    /// The paths of the spans the user has opened all the way, to their
    /// events. Never one which is collapsed too: collapsing a span takes it
    /// out, so that it opens again to its spans alone.
    full: HashSet<String>,
    /// The span the keys are on, once they have moved, and which of its
    /// events if they are on one of those rather than the span's own line.
    /// `None` for the span is the whole trace.
    selected: Option<(Option<SpanId>, Option<SpanRow>)>,
    /// The line it was on, for when it is no longer on show -- the tree
    /// was rendered again without it -- so the selection stays where it was
    /// on the screen rather than jumping back to the top.
    index: usize,
    /// Whether the whole trace is drawn as a span, its [`Tree::root`], above
    /// the outermost spans: a level above the top of the tree with no window,
    /// which left reaches from there. Here and not in the filter as the
    /// window is, since it holds no event the whole trace does not.
    ///
    /// Only read with no window, so a window typed in its place leaves it to
    /// be found again when the window goes; one moved from the keys takes it
    /// out, as it goes either way.
    rooted: bool,
}

/// A way for the window to move, which the view runs as a line: the filter
/// it is kept in is the session's, and moving it is a frame in the history
/// like any other change to the filter.
#[derive(Debug, PartialEq)]
pub(super) enum Shift {
    /// Down to the span of this path: its children are the new top level.
    Into(String),
    /// Up a level, to the window's parent, or to the whole trace.
    Out,
}

impl Shift {
    /// The line which moves the window, from the filter it is in now.
    pub(super) fn line(&self, tree: &Tree, filter: Option<Predicate>) -> String {
        let parent = match self {
            Shift::Into(path) => Some(path.as_str()),
            Shift::Out => tree
                .window
                .as_deref()
                .and_then(|w| w.rsplit_once(SPAN_SEPARATOR))
                .map(|(parent, _)| parent),
        };
        window_line(parent, filter)
    }
}

/// The line which moves the window in `filter` to the span at `path`, or to
/// the whole trace for `None`.
pub(super) fn window_line(path: Option<&str>, filter: Option<Predicate>) -> String {
    match path {
        Some(path) => format!(
            "view spans {}",
            Predicate::Atom(Atom::String(path.to_owned()))
        ),
        // `view` has no path for the whole trace, so the window is taken
        // out of the filter directly.
        None => filter_line(Predicate::with_span_window(filter, None)),
    }
}

/// A span on show, or one of its events, and what is drawn for it in the
/// tree column.
pub(super) struct TreeLine<'a> {
    /// The span, or the span the event is in.
    pub(super) node: &'a SpanNode,
    /// Which row of the span's events this line is, or `None` for the
    /// span's own.
    event: Option<usize>,
    /// Whether this is the blank line after a span's events, which the
    /// selection steps over.
    gap: bool,
    /// The tree in front of the name, the name, and the mark after it, fitted
    /// into [`TREE_WIDTH`].
    pub(super) cell: String,
    /// Where the search and highlighted terms are in [`TreeLine::cell`]: in
    /// the span's name, on its own line, and nowhere on its events'.
    pub(super) marked: Vec<Range<usize>>,
    /// Where the line would be with every span opened all the way, from
    /// nothing: what the position along the panel's border counts, so that
    /// opening and closing spans leaves it alone.
    pub(super) ordinal: usize,
    /// From one, at the top level on show, or zero for the window's own span;
    /// see [`SpanNav::top`].
    level: usize,
    /// The span at level one this one is inside, or itself.
    top: &'a SpanNode,
}

impl TreeLine<'_> {
    /// What the selection is kept by when it is on this line.
    fn key(&self) -> (Option<SpanId>, Option<SpanRow>) {
        let row = self.event.map(|i| SpanRow::new(self.node, i));
        (self.node.id, row)
    }

    /// [`TreeLine::cell`] as drawn in a tree column `width` wide: for an
    /// event row `squash` folded several events into, with how many at the
    /// right of the column, rather than at the start of the row's first cell.
    pub(super) fn drawn(&self, width: usize) -> Cow<'_, str> {
        let count = self
            .event
            .and_then(|i| self.node.events.counts.get(i))
            .filter(|&&n| n > 1);
        match count {
            Some(n) => {
                let count = format!("[{n}]");
                let pad = width.saturating_sub(self.cell.chars().count() + count.len());
                Cow::Owned(format!("{}{:pad$}{count}", self.cell, ""))
            }
            None => Cow::Borrowed(&self.cell),
        }
    }

    /// The cells of the line after the tree column's.
    pub(super) fn row(&self) -> &[String] {
        match self.event {
            Some(i) => &self.node.events.rows[i],
            None if self.gap => &[],
            None => &self.node.row,
        }
    }

    /// Where the search and highlighted terms are in [`TreeLine::row`].
    pub(super) fn found(&self) -> &[(usize, Range<usize>)] {
        match self.event {
            Some(i) => self.node.events.found.get(i).map_or(&[], Vec::as_slice),
            None if self.gap => &[],
            None => &self.node.found,
        }
    }
}

impl SpanNav {
    /// Every span on show, in the order drawn.
    pub(super) fn lines<'a>(&self, tree: &'a Tree) -> Vec<TreeLine<'a>> {
        let mut lines = Vec::new();
        let (top, level) = self.top(tree);
        self.walk(
            top,
            tree.histogram,
            level,
            &mut String::new(),
            None,
            &mut 0,
            &mut lines,
        );
        lines
    }

    /// The widest a line of the tree column can be, however its spans are
    /// opened and closed, so that the column holds still as they are.
    pub(super) fn widest(&self, tree: &Tree) -> usize {
        let (top, level) = self.top(tree);
        widest(top, tree.histogram, level, false, &mut String::new())
    }

    /// How many spans and events there are, on show or not.
    pub(super) fn total(&self, tree: &Tree) -> usize {
        self.top(tree).0.iter().map(|n| n.count).sum()
    }

    /// The spans the tree hangs from, and their level.
    ///
    /// The window's own span is above the others only where it has events,
    /// which have nowhere else to be drawn. It takes none of the [`LEVELS`].
    fn top<'a>(&self, tree: &'a Tree) -> (&'a [SpanNode], usize) {
        let root = std::slice::from_ref(&tree.root);
        if self.shows_root(tree) {
            (root, 1)
        } else if tree.window.is_some() && !tree.root.events.rows.is_empty() {
            (root, 0)
        } else {
            (&tree.root.children, 1)
        }
    }

    /// Whether the whole trace is at the top of the tree: where left has gone up to
    /// it, see [`SpanNav::rooted`], and where there are events but no spans for
    /// them to be in, which would otherwise look like a log with nothing in it.
    pub(super) fn shows_root(&self, tree: &Tree) -> bool {
        let only_root = tree.root.children.is_empty() && !tree.is_empty();
        tree.window.is_none() && (self.rooted || only_root)
    }

    /// The span or event selected: neither on the whole trace, which is no span of
    /// the model's, nor on a histogram's row, which is no event.
    pub(super) fn current(&self, tree: &Tree) -> Option<CurrentSelection> {
        let lines = self.lines(tree);
        let line = lines.get(self.selected(&lines))?;
        match line.event {
            Some(i) => line
                .node
                .events
                .ids
                .get(i)
                .copied()
                .map(CurrentSelection::Event),
            None => line.node.id.map(CurrentSelection::Span),
        }
    }

    /// What un-squashing the selected line would leave apart, as
    /// [`Squash::unsquashed`](crate::session::Squash::unsquashed) keeps it:
    /// nothing where the line is not squashed.
    pub(super) fn squashed(&self, tree: &Tree) -> Vec<CurrentSelection> {
        let lines = self.lines(tree);
        let Some(line) = lines.get(self.selected(&lines)) else {
            return Vec::new();
        };
        match line.event {
            Some(i) if line.node.events.counts.get(i).is_some_and(|&n| n > 1) => {
                vec![CurrentSelection::Event(line.node.events.ids[i])]
            }
            None if line.node.spans().len() > 1 => line
                .node
                .spans()
                .iter()
                .map(|&id| CurrentSelection::Span(id))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// Let go of the span or event selected, whose id is from a model which has
    /// been replaced, leaving the selection on the line it was on.
    pub(super) fn forget_selected(&mut self) {
        self.selected = None;
    }

    /// The index into `lines` of the selected one.
    pub(super) fn selected(&self, lines: &[TreeLine]) -> usize {
        self.selected
            .and_then(|selected| lines.iter().position(|l| l.key() == selected))
            .unwrap_or_else(|| {
                let at = self.index.min(lines.len().saturating_sub(1));
                // A gap is never first, so there is always a line above it.
                match lines.get(at) {
                    Some(l) if l.gap => at - 1,
                    _ => at,
                }
            })
    }

    /// Move the selection by `by`, `page` lines to a page. Both ends stop
    /// rather than wrap round, as the side bar's do.
    pub(super) fn step(&mut self, tree: &Tree, by: Scroll, page: u16) {
        let lines = self.lines(tree);
        let at = self.selected(&lines);
        let page = usize::from(page).max(1);
        let last = lines.len().saturating_sub(1);
        let to = match by {
            Scroll::Up => at.saturating_sub(1),
            Scroll::PageUp => at.saturating_sub(page),
            Scroll::Down => (at + 1).min(last),
            Scroll::PageDown => (at + page).min(last),
            Scroll::Home => 0,
            Scroll::End => last,
        };
        // A gap is never first, nor next to another, so there is always a
        // line to step on to past it, or back from it at the end.
        let down = matches!(by, Scroll::Down | Scroll::PageDown);
        let to = match lines.get(to) {
            Some(l) if l.gap && down && to < last => to + 1,
            Some(l) if l.gap => to - 1,
            _ => to,
        };
        self.index = to;
        self.selected = lines.get(to).map(TreeLine::key);
    }

    /// Move the selected span on to the next of collapsed, its spans on
    /// show, and its events on show as well, and round to collapsed again.
    /// With `all`, every span inside it down to the deepest level on show is
    /// put the same way -- as the window will be, if this moves it --
    /// otherwise those are left as they were. The spans below that are not
    /// on screen to see change, so are left as they were too.
    ///
    /// A span without spans inside it has only collapsed and its events to
    /// go between, since showing its spans would show nothing, and one
    /// without events only collapsed and its spans. With `all`, the events
    /// of the spans inside it on show count as its own.
    ///
    /// A span at the deepest level has its spans past what is drawn, so it
    /// opens to its events alone first. Opening it again moves the window
    /// down to the span at the top it is under -- the top level goes, and
    /// only what is inside that one span is kept, so the selection stays
    /// among its own -- and there it shows its spans and its events.
    ///
    /// With `alike`, every other span on show with the same name is put as
    /// the selected one is, and with `all` the spans inside each of them --
    /// those still on show, if the window moves.
    pub(super) fn expand(&mut self, tree: &Tree, all: bool, alike: bool) -> Option<Shift> {
        let lines = self.lines(tree);
        let line = lines.get(self.selected(&lines))?;
        let node = line.node;
        let deepest = !node.children.is_empty() && line.level >= LEVELS;
        let events = has_events(node, line.level, all);
        let (to, down) = match self.opening(node, line.level, all)? {
            // Its events alone would be nothing on show, so it goes straight
            // on down.
            Opening::Collapsed if deepest && !events => (Opening::Full, true),
            Opening::Full if deepest => (Opening::Full, true),
            Opening::Collapsed if !shows_spans(node, line.level) => (Opening::Full, false),
            Opening::Collapsed => (Opening::Spans, false),
            Opening::Spans if !events => (Opening::Collapsed, false),
            Opening::Spans => (Opening::Full, false),
            Opening::Full => (Opening::Collapsed, false),
        };
        self.put(&lines, line, to, all, alike, down)
    }

    /// [`SpanNav::expand`] the other way round: the span goes back from its
    /// events to its spans, to collapsed, and round to its events again.
    ///
    /// Except that a collapsed span at the top of a window moves the window
    /// up a level instead of going round, which is the way back from opening
    /// the deepest level -- and so does any key here in a window with nothing
    /// in it at all. At the top of the whole trace, up is to the root, and
    /// only the root itself, with nothing above it, goes round. A span at the
    /// deepest level goes between collapsed and its events, as one without
    /// spans does: this never moves the window down.
    pub(super) fn collapse(&mut self, tree: &Tree, all: bool) -> Option<Shift> {
        let lines = self.lines(tree);
        let up = tree.window.is_some() || !self.shows_root(tree);
        let Some(line) = lines.get(self.selected(&lines)) else {
            return up.then(|| self.up(tree)).flatten();
        };
        let node = line.node;
        let to = match self.opening(node, line.level, all) {
            Some(Opening::Collapsed) | None if line.level <= 1 && up => {
                self.selected = Some((node.id, None));
                return self.up(tree);
            }
            None => return None,
            Some(Opening::Full) if shows_spans(node, line.level) => Opening::Spans,
            Some(Opening::Full | Opening::Spans) => Opening::Collapsed,
            Some(Opening::Collapsed) if !has_events(node, line.level, all) => Opening::Spans,
            Some(Opening::Collapsed) => Opening::Full,
        };
        self.put(&lines, line, to, all, false, false)
    }

    /// Up a level from the top of the tree: the window up, or from the
    /// whole trace to the root above it, which leaves the filter alone.
    fn up(&mut self, tree: &Tree) -> Option<Shift> {
        let shift = tree.window.is_some().then_some(Shift::Out);
        self.rooted = shift.is_none();
        shift
    }

    /// Put the span of `line` as `to`, with `alike` every other span of
    /// `lines` with its name too, and with `all` every span inside those
    /// which is on show once they are, selecting the span -- its events may
    /// just have gone -- and, with `down`, moving the window down a level to
    /// show it so.
    fn put(
        &mut self,
        lines: &[TreeLine],
        line: &TreeLine,
        to: Opening,
        all: bool,
        alike: bool,
        down: bool,
    ) -> Option<Shift> {
        let node = line.node;
        let mut put = vec![line];
        if alike {
            // Moving the window down keeps only what is under the selected
            // span's top.
            put = lines
                .iter()
                .filter(|l| l.event.is_none() && !l.gap && l.node.name == node.name)
                .filter(|l| !down || std::ptr::eq(l.top, line.top))
                .collect();
        }
        for l in put {
            // Moving the window down takes the top level away, so the span is
            // drawn a level higher and one more level inside it comes on show.
            let level = l.level - usize::from(down);
            let depth = if all { LEVELS.saturating_sub(level) } else { 0 };
            self.open(l.node, to, depth);
        }
        self.selected = Some((node.id, None));
        if !down {
            return None;
        }
        // Down from the root is to the whole trace, which is no window.
        self.rooted = false;
        line.top
            .id
            .is_some()
            .then(|| Shift::Into(line.top.path.clone()))
    }

    /// What is collapsed and the path of the span selected, for the side bar
    /// of spans to follow. The root is not one of its spans, so it is told
    /// of neither.
    pub(super) fn fold(&self, tree: &Tree) -> Fold {
        let lines = self.lines(tree);
        let mut collapsed = self.collapsed.clone();
        collapsed.remove(ROOT_PATH);
        Fold {
            collapsed,
            selected: lines
                .get(self.selected(&lines))
                .filter(|l| l.node.id.is_some())
                .map(|l| l.node.path.clone()),
        }
    }

    /// Collapse and select as the side bar of spans has.
    ///
    /// A path not on show -- deeper than the tree goes, or outside the window
    /// -- selects the nearest span above it which is, and one with nothing
    /// above it on show leaves the selection alone: the window is the
    /// filter's, and is not moved by a selection.
    ///
    /// The side bar has spans and nothing else, so it opens and closes
    /// spans with nothing between: a span it opens is opened all the way,
    /// and one it closes is closed.
    pub(super) fn follow(&mut self, tree: &Tree, fold: &Fold) {
        // The side bar has no whole trace to have opened or closed, so it is
        // kept as it is.
        let root_collapsed = self.collapsed.contains(ROOT_PATH);
        let opened: Vec<String> = self
            .collapsed
            .difference(&fold.collapsed)
            .filter(|path| *path != ROOT_PATH)
            .cloned()
            .collect();
        self.full.extend(opened);
        self.full.retain(|path| !fold.collapsed.contains(path));
        self.collapsed = fold.collapsed.clone();
        if root_collapsed {
            self.collapsed.insert(ROOT_PATH.to_owned());
        }
        let Some(selected) = &fold.selected else {
            return;
        };
        let lines = self.lines(tree);
        let to = and_above(selected, SPAN_SEPARATOR)
            .find_map(|path| lines.iter().map(|l| l.node).find(|n| n.path == path));
        if let Some(node) = to {
            self.selected = Some((node.id, None));
            self.index = self.selected(&lines);
        }
    }

    /// The window to move to for the span at `path` to be among the levels on
    /// show: `window`, where it is the one there is and the span already is.
    /// Otherwise the one which puts the span at the deepest level, or none
    /// where the whole trace has it on show.
    pub(super) fn window_onto(&mut self, path: &str, window: Option<String>) -> Option<String> {
        let depth = |path: &str| path.split(SPAN_SEPARATOR).count();
        let on_show = match &window {
            Some(w) => tree::is_inside(path, w, SPAN_SEPARATOR) && depth(path) <= depth(w) + LEVELS,
            // The root takes a level of its own.
            None => depth(path) + usize::from(self.rooted) <= LEVELS,
        };
        if on_show {
            return window;
        }
        self.rooted = false;
        and_above(path, SPAN_SEPARATOR)
            .nth(LEVELS)
            .map(str::to_owned)
    }

    /// Select a span or event, opening what it is inside, if it is in the tree.
    pub(super) fn select(&mut self, tree: &Tree, item: CurrentSelection) -> bool {
        let mut above = Vec::new();
        let Some((node, event)) = find(self.top(tree).0, item, &mut above) else {
            return false;
        };
        for span in above {
            self.collapsed.remove(&span.path);
        }
        if event.is_some() {
            self.open(node, Opening::Full, 0);
        }
        self.selected = Some((node.id, event.map(|i| SpanRow::new(node, i))));
        self.index = self.selected(&self.lines(tree));
        true
    }

    /// How much of what is inside `node`, at `level`, is on show, or `None`
    /// for a span with nothing inside it to show: no spans and no events.
    ///
    /// A span at the deepest level with spans inside it is taken as one
    /// with only events, since its spans are past what is drawn: it is
    /// collapsed unless its events are on show, whatever it was left as.
    ///
    /// With `all`, a span is all the way open with the spans inside it, so
    /// their events count as its own; see [`has_events`].
    fn opening(&self, node: &SpanNode, level: usize, all: bool) -> Option<Opening> {
        if node.children.is_empty() && node.events.rows.is_empty() {
            return None;
        }
        let spans = shows_spans(node, level);
        Some(if self.collapsed.contains(&node.path) {
            Opening::Collapsed
        } else if self.full.contains(&node.path) && has_events(node, level, all) {
            Opening::Full
        } else if spans {
            Opening::Spans
        } else {
            Opening::Collapsed
        })
    }

    /// Put `node` as `to`, and the spans inside it `depth` levels down.
    fn open(&mut self, node: &SpanNode, to: Opening, depth: usize) {
        // Only a span with spans inside it is ever put in `collapsed`: one
        // with only events is collapsed by being left out of `full`, so that
        // the side bar of spans, which has no events, never marks it.
        let spans = !node.children.is_empty();
        match to {
            Opening::Collapsed => {
                if spans {
                    self.collapsed.insert(node.path.clone());
                }
                self.full.remove(&node.path);
            }
            Opening::Spans => {
                self.collapsed.remove(&node.path);
                self.full.remove(&node.path);
            }
            Opening::Full => {
                self.collapsed.remove(&node.path);
                self.full.insert(node.path.clone());
            }
        }
        if depth > 0 {
            for child in &node.children {
                self.open(child, to, depth - 1);
            }
        }
    }

    /// Add the lines for `nodes`, siblings at `level`, and those of what is
    /// on show inside them. `rails` is the tree drawn in front of their
    /// branches: a line down past them for each level above with more to
    /// come below. `top` is the span `nodes` are drawn inside, at level one if it
    /// is no higher, and `count` the [`TreeLine::ordinal`] of the next line.
    #[allow(
        clippy::too_many_arguments,
        reason = "the state of a recursive walk, which a struct would only rename"
    )]
    fn walk<'a>(
        &self,
        nodes: &'a [SpanNode],
        histogram: bool,
        level: usize,
        rails: &mut String,
        top: Option<&'a SpanNode>,
        count: &mut usize,
        lines: &mut Vec<TreeLine<'a>>,
    ) {
        for (i, node) in nodes.iter().enumerate() {
            let last = i + 1 == nodes.len();
            // The first spans hang from nothing, so have no branch to draw.
            let branch = match top {
                None => "",
                Some(_) => tree::branch(last),
            };
            let opening = self.opening(node, level, false);
            let shown = shows_spans(node, level);
            let mark = match opening {
                Some(Opening::Collapsed) => COLLAPSED,
                Some(Opening::Spans) => EXPANDED,
                // Its events are on show, but not the spans past the deepest
                // level.
                Some(Opening::Full) if !shown && !node.children.is_empty() => COLLAPSED,
                Some(Opening::Full) | None => "",
            };
            // Kept with the mark rather than the name, so cutting a long name
            // short never cuts the count. A histogram's rows are no count of
            // anything.
            let mark = match node.events.events() {
                n if n > 0 && !histogram => format!(" ({n}){mark}"),
                _ => mark.to_owned(),
            };
            let hangs = top.is_some();
            let top = top.filter(|_| level > 1).unwrap_or(node);
            let (cell, marked) = cell(
                &format!("{rails}{branch}"),
                &node.name,
                &mark,
                &node.name_found,
            );
            lines.push(TreeLine {
                node,
                event: None,
                gap: false,
                cell,
                marked,
                ordinal: *count,
                level,
                top,
            });
            *count += 1;

            let spans = shown && opening != Some(Opening::Collapsed);
            let len = rails.len();
            if hangs {
                rails.push_str(tree::rail(last));
            }
            if opening == Some(Opening::Full) {
                // The tree carries on down past the events to the spans
                // after them, so the line down to those is drawn beside them.
                let cell = format!("{rails}{}", if spans { "│" } else { "" });
                for i in 0..node.events.rows.len() {
                    lines.push(TreeLine {
                        node,
                        event: Some(i),
                        gap: false,
                        cell: cell.clone(),
                        marked: Vec::new(),
                        ordinal: *count + i,
                        level,
                        top,
                    });
                }
                lines.push(TreeLine {
                    node,
                    event: None,
                    gap: true,
                    cell,
                    marked: Vec::new(),
                    ordinal: *count + node.events.rows.len(),
                    level,
                    top,
                });
            }
            *count += node.events.rows.len();
            if spans {
                self.walk(
                    &node.children,
                    histogram,
                    level + 1,
                    rails,
                    Some(top),
                    count,
                    lines,
                );
            } else {
                *count += node.children.iter().map(|c| c.count).sum::<usize>();
            }
            rails.truncate(len);
        }
    }
}

/// The node among `nodes`, or inside them, which is the span `item`, or has
/// the event `item` on one of its rows, and which row. The nodes it is inside
/// are left in `above`.
fn find<'a>(
    nodes: &'a [SpanNode],
    item: CurrentSelection,
    above: &mut Vec<&'a SpanNode>,
) -> Option<(&'a SpanNode, Option<usize>)> {
    for node in nodes {
        match item {
            CurrentSelection::Span(id) if node.spans().contains(&id) => return Some((node, None)),
            CurrentSelection::Event(id) if let Some(row) = node.events.row_of(id) => {
                return Some((node, Some(row)));
            }
            _ => {}
        }
        above.push(node);
        if let Some(found) = find(&node.children, item, above) {
            return Some(found);
        }
        above.pop();
    }
    None
}

/// [`SpanNav::widest`] for `nodes`, siblings at `level`, as
/// [`SpanNav::walk`] would draw them with every span opened all the way, but
/// each marked as though collapsed: a span shows a mark of that width unless
/// it is open, and one open all the way shows none. `hangs` is whether they
/// are drawn inside another.
fn widest(
    nodes: &[SpanNode],
    histogram: bool,
    level: usize,
    hangs: bool,
    rails: &mut String,
) -> usize {
    let mut max = 0;
    for (i, node) in nodes.iter().enumerate() {
        let last = i + 1 == nodes.len();
        let branch = if hangs { tree::branch(last) } else { "" };
        let events = node.events.rows.len();
        let mut mark = match node.events.events() {
            n if n > 0 && !histogram => format!(" ({n})"),
            _ => String::new(),
        };
        if events > 0 || !node.children.is_empty() {
            mark.push_str(COLLAPSED);
        }
        let (cell, _) = cell(&format!("{rails}{branch}"), &node.name, &mark, &[]);
        max = max.max(cell.chars().count());

        let len = rails.len();
        if hangs {
            rails.push_str(tree::rail(last));
        }
        if events > 0 {
            // The line down beside the events to the spans after them.
            max = max.max(rails.chars().count() + 1);
        }
        if let Some(&n) = node.events.counts.iter().max()
            && n > 1
        {
            max = max.max(rails.chars().count() + format!("│ [{n}]").chars().count());
        }
        if shows_spans(node, level) {
            max = max.max(widest(&node.children, histogram, level + 1, true, rails));
        }
        rails.truncate(len);
    }
    max
}

/// Whether the spans inside `node`, at `level`, can be drawn: whether it has
/// any, and they are not past the deepest level.
fn shows_spans(node: &SpanNode, level: usize) -> bool {
    !node.children.is_empty() && level < LEVELS
}

/// Whether `node`, at `level`, has events to show: its own, or with `all`,
/// those of the spans inside it which are on show.
fn has_events(node: &SpanNode, level: usize, all: bool) -> bool {
    !node.events.rows.is_empty()
        || all
            && shows_spans(node, level)
            && node.children.iter().any(|c| has_events(c, level + 1, all))
}

/// A line of the tree column, the name cut short so that the tree in front
/// of it and the mark after it both fit: those are what say where the span
/// is, and a name can be read from its start.
///
/// With it, `found` moved from the name into the line: what is past the end
/// of what is kept of the name is cut off with it.
fn cell(tree: &str, name: &str, mark: &str, found: &[Range<usize>]) -> (String, Vec<Range<usize>>) {
    let before = tree.chars().count();
    let room = usize::from(TREE_WIDTH).saturating_sub(before + mark.chars().count());
    // At least a column, since `truncate` leaves a line alone at a width of
    // nothing.
    let room = u16::try_from(room).unwrap_or(u16::MAX).max(1);
    // A name is one line of the column, whatever the span was given.
    let name = name.lines().next().unwrap_or("");
    let shown = kept(name, room);
    let found = found
        .iter()
        .filter(|r| r.start < shown)
        .map(|r| before + r.start..before + r.end.min(shown))
        .collect();
    (format!("{tree}{}{mark}", truncate(name, room)), found)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::{
        cmd::{Column, args::parse_args},
        data::{
            display::{Cache, DataKind},
            model::Model,
        },
        session::{State, ViewMode},
    };

    /// An event at a time, in the spans named, root first.
    fn spanned(micros: u32, spans: &[&str]) -> String {
        let spans: Vec<String> = spans
            .iter()
            .map(|name| format!(r#"{{"name":"{name}"}}"#))
            .collect();
        format!(
            r#"{{"timestamp":"2026-08-24T07:04:38.{micros:06}Z","level":"INFO","fields":{{"message":"m"}},"spans":[{}]}}"#,
            spans.join(",")
        )
    }

    /// A filter as a line reads it.
    fn filter(line: &str) -> Predicate {
        Predicate::parse(&parse_args(line).unwrap(), &Model::new()).unwrap()
    }

    /// The spans view of a model with an event in each of `paths`, in order,
    /// filtered by `filter`.
    fn filtered(paths: &[&[&str]], filter: Option<Predicate>) -> Arc<Tree> {
        let lines = paths
            .iter()
            .enumerate()
            .map(|(i, path)| spanned(i as u32, path));
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            histogram: false,
            filter,
            ..State::default()
        };
        match Cache::new().render(&Model::from_lines(lines), &state).kind {
            DataKind::Tree(tree) => tree,
            other => panic!("not a tree: {other:?}"),
        }
    }

    /// The spans view of `paths` with its window on `window`.
    fn windowed(paths: &[&[&str]], window: Option<&str>) -> Arc<Tree> {
        filtered(paths, Predicate::with_span_window(None, window))
    }

    /// `a > b > c > d`, with `b2` beside `b` and `x > y` beside `a`: four
    /// levels, one more than is shown at once.
    const DEEP: &[&[&str]] = &[&["a", "b", "c", "d"], &["a", "b2"], &["x", "y"]];

    fn cells(nav: &SpanNav, tree: &Tree) -> Vec<String> {
        nav.lines(tree).into_iter().map(|l| l.cell).collect()
    }

    fn selected(nav: &SpanNav, tree: &Tree) -> String {
        let lines = nav.lines(tree);
        lines[nav.selected(&lines)].node.name.clone()
    }

    #[test]
    fn the_current_span_or_event_is_the_selected_line() {
        let tree = filtered(&[&["a"], &["a"]], None);
        let mut nav = SpanNav::default();
        assert_eq!(
            nav.current(&tree),
            Some(CurrentSelection::Span(SpanId::from_index(0)))
        );
        nav.expand(&tree, false, false);
        let mut events = Vec::new();
        for _ in 0..2 {
            nav.step(&tree, Scroll::Down, 1);
            events.push(nav.current(&tree));
        }
        assert_eq!(
            events,
            [0, 1].map(|i| Some(CurrentSelection::Event(EventId::from_index(i))))
        );
    }

    #[test]
    fn the_tree_column_is_as_wide_however_the_spans_are_opened() {
        // Open all the way, a span with spans inside it drops its mark, so a
        // column sized to the lines on show narrows as it opens and widens
        // again as it closes.
        let tree = filtered(&[&["alpha"], &["alpha", "b"]], None);
        let mut nav = SpanNav::default();
        let mut drawn = Vec::new();
        for _ in 0..3 {
            let cells = cells(&nav, &tree);
            drawn.push(cells.iter().map(|c| c.chars().count()).max().unwrap());
            assert_eq!(nav.widest(&tree), 11);
            nav.expand(&tree, false, false);
        }
        assert_eq!(drawn, [11, 10, 11]);
    }

    /// Move the selection down to the span named `name`.
    fn select(nav: &mut SpanNav, tree: &Tree, name: &str) {
        nav.step(tree, Scroll::PageUp, u16::MAX);
        while selected(nav, tree) != name {
            nav.step(tree, Scroll::Down, 1);
        }
    }

    #[test]
    fn a_histogram_s_spans_carry_no_count_of_their_rows() {
        let lines = DEEP
            .iter()
            .enumerate()
            .map(|(i, path)| spanned(i as u32, path));
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            histogram: true,
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines(lines), &state).kind
        else {
            panic!("not a tree");
        };
        assert_eq!(
            cells(&SpanNav::default(), &tree),
            ["a ▾", "├─ b ▾", "│  └─ c ▸", "└─ b2 ▸", "x ▾", "└─ y ▸"]
        );
    }

    #[test]
    fn the_tree_opens_three_levels_deep_and_shows_the_fourth_collapsed() {
        let tree = windowed(DEEP, None);
        assert_eq!(
            cells(&SpanNav::default(), &tree),
            [
                "a ▾",
                "├─ b ▾",
                "│  └─ c ▸",
                "└─ b2 (1) ▸",
                "x ▾",
                "└─ y (1) ▸"
            ]
        );
    }

    #[test]
    fn the_selection_stops_at_both_ends() {
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        nav.step(&tree, Scroll::Up, 1);
        assert_eq!(selected(&nav, &tree), "a");
        nav.step(&tree, Scroll::PageDown, 100);
        assert_eq!(selected(&nav, &tree), "y");
        nav.step(&tree, Scroll::Down, 1);
        assert_eq!(selected(&nav, &tree), "y");
    }

    #[test]
    fn home_and_end_go_to_the_first_and_last_spans() {
        // A page from the middle would stop short of either end, so these
        // are the only keys which reach them in one press.
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        nav.step(&tree, Scroll::Down, 1);
        nav.step(&tree, Scroll::End, 1);
        assert_eq!(selected(&nav, &tree), "y");
        nav.step(&tree, Scroll::Home, 1);
        assert_eq!(selected(&nav, &tree), "a");
    }

    #[test]
    fn left_collapses_a_span_and_right_opens_it_as_it_was() {
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree), ["a ▸", "x ▾", "└─ y (1) ▸"]);

        // Only `a` opens: what is inside it is left as it was, open here.
        assert_eq!(nav.expand(&tree, false, false), None);
        assert_eq!(cells(&nav, &tree), cells(&SpanNav::default(), &tree));

        // And shut, where it was shut before `a` was.
        select(&mut nav, &tree, "b");
        nav.collapse(&tree, false);
        select(&mut nav, &tree, "a");
        nav.collapse(&tree, false);
        nav.expand(&tree, false, false);
        assert_eq!(
            cells(&nav, &tree),
            ["a ▾", "├─ b ▸", "└─ b2 (1) ▸", "x ▾", "└─ y (1) ▸"]
        );
    }

    #[test]
    fn left_and_right_do_nothing_to_a_span_with_nothing_inside_it() {
        // Collapsing it would mark it as though it had something to hide.
        // The event's own `k` is read before `b2`'s, so the filter leaves it
        // out, while `b2` is kept for its own.
        let line = r#"{"timestamp":"2026-08-24T07:04:38.000000Z","level":"INFO","fields":{"message":"m","k":1},"spans":[{"name":"a"},{"name":"b2","k":2}]}"#;
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            histogram: false,
            filter: Some(filter("field(k) == 2")),
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines([line]), &state).kind
        else {
            panic!("not a tree");
        };
        assert_eq!(cells(&SpanNav::default(), &tree), ["a ▾", "└─ b2"]);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b2");
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(nav.expand(&tree, false, false), None);
        assert_eq!(cells(&nav, &tree), cells(&SpanNav::default(), &tree));
    }

    #[test]
    fn a_span_with_spans_but_no_events_goes_between_collapsed_and_its_spans() {
        // Its events on show would be no more than a blank line under it.
        // Opening all of `a` puts `b` as `a` is, so that is skipped too.
        let tree = windowed(&[&["a", "b", "c"], &["a"]], None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b ▸"]);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b ▾", "   └─ c (1) ▸"]);
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b ▸"]);
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b ▾", "   └─ c (1) ▸"]);

        select(&mut nav, &tree, "a");
        nav.expand(&tree, true, false);
        assert_eq!(
            cells(&nav, &tree),
            [
                "a (1)",
                "│",
                "│",
                "└─ b ▾",
                "   └─ c (1)",
                "      ",
                "      "
            ]
        );
    }

    #[test]
    fn events_with_no_spans_at_all_are_under_the_root() {
        let tree = windowed(&[&[], &[]], None);
        let mut nav = SpanNav::default();
        assert_eq!(cells(&nav, &tree), ["<root> (2) ▸"]);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree).len(), 4);
        // There is nothing above it to go up to, so left only goes round.
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree), ["<root> (2) ▸"]);
    }

    #[test]
    fn with_shift_a_span_counts_the_events_of_the_spans_inside_it() {
        // `a` has no events of its own, so alone it has only two states, but
        // with shift opening it all the way shows `b`'s events. Under the
        // root, since left on a collapsed span at the top goes up to it.
        let tree = windowed(&[&["a", "b"]], None);
        let mut nav = SpanNav {
            rooted: true,
            ..SpanNav::default()
        };
        select(&mut nav, &tree, "a");
        let full = ["<root> ▾", "└─ a ▾", "   └─ b (1)", "      ", "      "];
        nav.expand(&tree, true, false);
        assert_eq!(cells(&nav, &tree), full);
        nav.expand(&tree, true, false);
        assert_eq!(cells(&nav, &tree), ["<root> ▾", "└─ a ▸"]);
        nav.expand(&tree, true, false);
        assert_eq!(cells(&nav, &tree), ["<root> ▾", "└─ a ▾", "   └─ b (1) ▸"]);
        nav.collapse(&tree, true);
        assert_eq!(cells(&nav, &tree), ["<root> ▾", "└─ a ▸"]);
        nav.collapse(&tree, true);
        assert_eq!(cells(&nav, &tree), full);
        // Without shift, `a` alone still has two.
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["<root> ▾", "└─ a ▸"]);
    }

    #[test]
    fn opening_the_deepest_level_moves_the_window_to_its_top_span() {
        // `x` is beside `a`, not inside it, so it goes with the level `a` is
        // on; `b2` is inside `a`, so it stays. `c` has no events of its own
        // to show first, so it goes straight down.
        let mut nav = SpanNav::default();
        let tree = windowed(DEEP, None);
        select(&mut nav, &tree, "c");
        let shift = nav.expand(&tree, false, false);
        assert_eq!(shift, Some(Shift::Into("a.0".to_owned())));
        assert_eq!(shift.unwrap().line(&tree, None), r#"view spans "a.0""#);

        let tree = windowed(DEEP, Some("a"));
        assert_eq!(
            cells(&nav, &tree),
            ["b ▾", "└─ c ▾", "   └─ d (1) ▸", "b2 (1) ▸"]
        );
        assert_eq!(selected(&nav, &tree), "c");
    }

    #[test]
    fn the_deepest_level_opens_to_its_events_and_then_moves_the_window() {
        // Its spans are past what is drawn, but its events are not: those
        // are shown where it is, and its spans only once asked for again.
        let mut nav = SpanNav::default();
        let tree = windowed(DEEPER, None);
        select(&mut nav, &tree, "c");
        assert_eq!(nav.expand(&tree, false, false), None);
        assert_eq!(
            cells(&nav, &tree),
            [
                "a (1) ▾",
                "├─ b (1) ▾",
                "│  └─ c (1) ▸",
                "│     ",
                "│     ",
                "└─ b2 (1) ▸"
            ]
        );
        assert_eq!(selected(&nav, &tree), "c");

        assert_eq!(
            nav.expand(&tree, false, false),
            Some(Shift::Into("a.0".to_owned()))
        );
        let tree = windowed(DEEPER, Some("a"));
        assert_eq!(
            cells(&nav, &tree),
            [
                "a (1) ▾",
                "├─ b (1) ▾",
                "│  └─ c (1)",
                "│     │",
                "│     │",
                "│     └─ d (1) ▸",
                "└─ b2 (1) ▸"
            ]
        );
    }

    #[test]
    fn left_at_the_top_moves_the_window_up_a_level() {
        let mut nav = SpanNav::default();
        let tree = windowed(DEEP, Some("a |> b"));
        assert_eq!(cells(&nav, &tree), ["c ▾", "└─ d (1) ▸"]);

        // `c` is open, so the first press closes it and the second, with
        // nothing of it left on show, goes up.
        assert_eq!(nav.collapse(&tree, false), None);
        let shift = nav.collapse(&tree, false).unwrap();
        assert_eq!(shift, Shift::Out);
        assert_eq!(shift.line(&tree, None), r#"view spans "a.0""#);
        // Below the top, a span with nothing open does nothing.
        nav.step(&tree, Scroll::Down, 1);
        assert_eq!(cells(&nav, &tree), ["c ▸"]);
    }

    #[test]
    fn up_from_a_root_takes_the_window_out_of_the_filter() {
        // `view` has no path for the whole trace, and the rest of the filter
        // is not the tree's to touch.
        let with = filter("level == info & span >>> a");
        let tree = filtered(DEEP, Some(with.clone()));
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b2");

        let shift = nav.collapse(&tree, false).unwrap();
        assert_eq!(
            shift.line(&tree, Some(with)),
            format!("filter {}", filter("level == info"))
        );
        let alone = windowed(DEEP, Some("a"));
        let window = Predicate::with_span_window(None, Some("a"));
        assert_eq!(shift.line(&alone, window), "filter");
    }

    /// `DEEP`, with an event outside every span as well.
    const UNSPANNED: &[&[&str]] = &[&["a", "b", "c", "d"], &["a", "b2"], &[], &["x", "y"]];

    #[test]
    fn the_root_is_not_on_show_until_left_is_pressed_at_the_top() {
        // The first three levels are the trace's own spans: the root would
        // take one of them for a line with nothing of its own.
        let tree = windowed(UNSPANNED, None);
        let mut nav = SpanNav::default();
        assert_eq!(
            cells(&nav, &tree),
            cells(&SpanNav::default(), &windowed(DEEP, None))
        );

        // From any span at the top, once it is collapsed, as up out of a
        // window is; the filter is left alone, so there is no line to run.
        select(&mut nav, &tree, "x");
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(
            cells(&nav, &tree),
            [
                "<root> (1) ▾",
                "├─ a ▾",
                "│  ├─ b ▸",
                "│  └─ b2 (1) ▸",
                "└─ x ▸"
            ]
        );
        // The selection stays on the span it went up from.
        assert_eq!(selected(&nav, &tree), "x");
    }

    #[test]
    fn the_root_opens_to_the_events_outside_every_span() {
        let tree = windowed(UNSPANNED, None);
        let mut nav = SpanNav::default();
        nav.collapse(&tree, false);
        nav.collapse(&tree, false);
        select(&mut nav, &tree, "<root>");
        nav.expand(&tree, false, false);
        let lines = nav.lines(&tree);
        assert_eq!(lines[1].cell, "│");
        assert_eq!(lines[1].row(), tree.root.events.rows[0]);
        assert_eq!(lines[3].cell, "├─ a ▸");
    }

    #[test]
    fn at_the_root_there_is_nothing_further_up_so_left_goes_round() {
        // Round to its events, as a span below the top goes.
        let tree = windowed(UNSPANNED, None);
        let mut nav = SpanNav::default();
        nav.collapse(&tree, false);
        nav.collapse(&tree, false);
        select(&mut nav, &tree, "<root>");
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree), ["<root> (1) ▸"]);
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree)[..2], ["<root> (1)", "│"]);
    }

    #[test]
    fn opening_the_deepest_level_under_the_root_goes_back_to_the_whole_trace() {
        // Down from the root is to no window at all, which has no line to
        // run either.
        let tree = windowed(UNSPANNED, None);
        let mut nav = SpanNav::default();
        nav.collapse(&tree, false);
        nav.collapse(&tree, false);
        nav.expand(&tree, false, false);
        select(&mut nav, &tree, "b");
        assert_eq!(nav.expand(&tree, false, false), None);
        assert_eq!(cells(&nav, &tree)[..3], ["a ▾", "├─ b ▾", "│  └─ c ▸"]);
        assert_eq!(selected(&nav, &tree), "b");
    }

    #[test]
    fn the_root_is_not_a_span_the_side_bar_is_told_of() {
        // It lists only the trace's spans, so has no line for it.
        let tree = windowed(UNSPANNED, None);
        let mut nav = SpanNav::default();
        nav.collapse(&tree, false);
        nav.collapse(&tree, false);
        select(&mut nav, &tree, "<root>");
        nav.collapse(&tree, false);
        assert_eq!(nav.fold(&tree), fold(&["a.0"], None));

        // And what it hands back leaves the root as it was.
        nav.follow(&tree, &fold(&["a.0"], Some("x.0")));
        assert_eq!(cells(&nav, &tree), ["<root> (1) ▸"]);
    }

    #[test]
    fn up_out_of_a_window_is_to_the_whole_trace_without_its_root() {
        // A window typed over the root leaves it for when the window goes,
        // but the keys go up a level at a time. `a` was collapsed on the way
        // up to the root, and is still.
        let mut nav = SpanNav::default();
        let tree = windowed(UNSPANNED, None);
        nav.collapse(&tree, false);
        nav.collapse(&tree, false);
        let tree = windowed(UNSPANNED, Some("a"));
        assert_eq!(cells(&nav, &tree)[0], "b ▾");
        select(&mut nav, &tree, "b");
        nav.collapse(&tree, false);
        assert_eq!(nav.collapse(&tree, false), Some(Shift::Out));
        let tree = windowed(UNSPANNED, None);
        assert_eq!(cells(&nav, &tree)[0], "a ▸");
    }

    #[test]
    fn a_window_with_nothing_in_it_still_has_a_way_up() {
        // The tree is empty, so there is no line to press left on: without
        // this, the only way out would be to retype the filter.
        let tree = windowed(DEEP, Some("x |> z"));
        assert!(cells(&SpanNav::default(), &tree).is_empty());
        let shift = SpanNav::default().collapse(&tree, false).unwrap();
        assert_eq!(shift.line(&tree, None), r#"view spans "x.0""#);
    }

    #[test]
    fn a_window_s_own_events_are_shown_in_its_span() {
        // They are in none of the spans inside it, so without it there would
        // be nowhere to see them, though the filter keeps them.
        let mut nav = SpanNav::default();
        let tree = windowed(&[&["a", "b"], &["b", "c"], &["b"]], Some("b.1"));
        assert_eq!(cells(&nav, &tree), ["b (1) ▾", "└─ c (1) ▸"]);
        assert_eq!(nav.total(&tree), 4);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["b (1)", "│", "│", "└─ c (1) ▸"]);

        // It is inside another span only once it has been closed.
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree), ["b (1) ▸"]);
        assert_eq!(nav.collapse(&tree, false), Some(Shift::Out));

        let tree = windowed(DEEP, Some("x |> y"));
        assert_eq!(cells(&SpanNav::default(), &tree), ["y (1) ▸"]);
    }

    #[test]
    fn a_window_s_own_span_takes_none_of_the_levels() {
        let paths: &[&[&str]] = &[&["a"], &["a", "b", "c", "d", "e"]];
        let mut nav = SpanNav::default();
        let tree = windowed(paths, Some("a"));
        assert_eq!(
            cells(&nav, &tree),
            ["a (1) ▾", "└─ b ▾", "   └─ c ▾", "      └─ d ▸"]
        );
        select(&mut nav, &tree, "d");
        assert_eq!(
            nav.expand(&tree, false, false),
            Some(Shift::Into("a.0 |> b.0".to_owned()))
        );
    }

    #[test]
    fn a_window_is_the_one_span_its_path_names() {
        // Two spans called `call`, told apart only by their fields: a path
        // is ids, which tell them apart, so the window is one of them.
        let lines = [
            r#"{"timestamp":"2026-08-24T07:04:38.000001Z","fields":{"message":"m"},"spans":[{"name":"call","n":1},{"name":"one"}]}"#,
            r#"{"timestamp":"2026-08-24T07:04:38.000002Z","fields":{"message":"m"},"spans":[{"name":"call","n":2},{"name":"two"}]}"#,
        ];
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            histogram: false,
            filter: Predicate::with_span_window(None, Some("call.1")),
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines(lines), &state).kind
        else {
            panic!("not a tree");
        };
        assert_eq!(cells(&SpanNav::default(), &tree), ["two (1) ▸"]);
    }

    #[test]
    fn a_long_name_is_cut_short_and_its_mark_kept() {
        // The mark is what says there is more inside, so it outlives the name.
        let long = "n".repeat(40);
        let tree = windowed(&[&["a", "b", &long, "d"]], None);
        let cells = cells(&SpanNav::default(), &tree);

        assert!(cells[2].chars().count() <= usize::from(TREE_WIDTH));
        assert!(cells[2].starts_with("   └─ nnn"), "{cells:?}");
        assert!(cells[2].ends_with("n... ▸"), "{cells:?}");
    }

    #[test]
    fn a_mark_in_a_name_moves_with_it_and_is_cut_short_with_it() {
        // A mark which runs past what is kept of the name stops where the
        // name does, and one which starts past it is not drawn on the dots.
        let long = "n".repeat(40);
        let (cell, marked) = cell("├─ ", &long, " ▸", &[1..3, 20..30, 35..38]);
        let kept = cell.chars().count() - "... ▸".chars().count();
        assert_eq!(marked, [4..6, 23..kept]);
    }

    /// What `nav` has collapsed and selected, as the side bar would be told.
    fn fold(collapsed: &[&str], selected: Option<&str>) -> Fold {
        Fold {
            collapsed: collapsed.iter().map(|p| p.to_string()).collect(),
            selected: selected.map(str::to_owned),
        }
    }

    #[test]
    fn the_tree_hands_over_what_it_has_collapsed_and_the_path_selected() {
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        nav.collapse(&tree, false);
        assert_eq!(nav.fold(&tree), fold(&["a.0 |> b.0"], Some("a.0 |> b.0")));
    }

    #[test]
    fn the_tree_follows_what_the_side_bar_collapses_and_selects() {
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        nav.follow(&tree, &fold(&["a.0"], Some("x.0 |> y.0")));
        assert_eq!(cells(&nav, &tree), ["a ▸", "x ▾", "└─ y (1) ▸"]);
        assert_eq!(selected(&nav, &tree), "y");
    }

    #[test]
    fn a_path_deeper_than_the_tree_shows_selects_the_nearest_span_above_it() {
        // The side bar shows every level, the tree three: `d` is behind `c`'s
        // mark, and the window is the filter's, not the selection's, to move.
        let tree = windowed(DEEP, None);
        let mut nav = SpanNav::default();
        nav.follow(&tree, &fold(&[], Some("a.0 |> b.0 |> c.0 |> d.0")));
        assert_eq!(selected(&nav, &tree), "c");
    }

    #[test]
    fn a_path_with_nothing_on_show_leaves_the_selection_alone() {
        // `<no span>`, or a span outside the window: jumping to the top would
        // lose the user's place for nothing.
        let tree = windowed(DEEP, Some("a"));
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b2");
        for path in ["<no span>", "x.0 |> y.0"] {
            nav.follow(&tree, &fold(&[], Some(path)));
            assert_eq!(selected(&nav, &tree), "b2", "{path}");
        }
    }

    #[test]
    fn spans_with_the_same_name_are_collapsed_and_selected_apart() {
        // Their ids are numbered, so their paths are their own: collapsing
        // or selecting the second leaves the first alone.
        let lines = [
            r#"{"timestamp":"2026-08-24T07:04:38.000000Z","level":"INFO","fields":{"message":"m"},"spans":[{"name":"a","n":1},{"name":"b"}]}"#,
            r#"{"timestamp":"2026-08-24T07:04:38.000001Z","level":"INFO","fields":{"message":"m"},"spans":[{"name":"a","n":2},{"name":"b"}]}"#,
        ];
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines(lines), &state).kind
        else {
            panic!("not a tree");
        };
        let mut nav = SpanNav::default();
        nav.follow(&tree, &fold(&["a.1"], Some("a.1")));
        assert_eq!(cells(&nav, &tree), ["a ▾", "└─ b (1) ▸", "a ▸"]);
        let lines = nav.lines(&tree);
        assert_eq!(nav.selected(&lines), 2);

        nav.step(&tree, Scroll::Up, 1);
        nav.step(&tree, Scroll::Up, 1);
        nav.collapse(&tree, false);
        nav.step(&tree, Scroll::Down, 1);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a ▸", "a ▾", "└─ b (1) ▸"]);
        assert_eq!(nav.fold(&tree), fold(&["a.0"], Some("a.1")));
    }

    /// `a`, with an event of its own and `b` inside it, which has one too.
    const NESTED: &[&[&str]] = &[&["a"], &["a", "b"]];

    #[test]
    fn expanding_steps_a_span_through_its_spans_its_events_and_collapsed() {
        // Only `a` opens to its events: `b` is left showing as it was.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
        assert_eq!(nav.expand(&tree, false, false), None);
        assert_eq!(cells(&nav, &tree), ["a (1)", "│", "│", "└─ b (1) ▸"]);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▸"]);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
    }

    #[test]
    fn a_count_of_squashed_events_is_drawn_in_the_tree_column() {
        // The tree column is empty beside an event, so the count goes there
        // rather than pushing the row's first cell along. The span's own
        // count is of events, not rows.
        let lines = [
            spanned(0, &["a"]),
            spanned(1, &["a"]),
            spanned(2, &["a", "b"]),
        ];
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            squash: crate::session::Squash {
                events: true,
                spans: false,
                unsquashed: Vec::new(),
            },
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines(lines), &state).kind
        else {
            panic!("not a tree");
        };
        let mut nav = SpanNav::default();
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (2)", "│", "│", "└─ b (1) ▸"]);
        assert_eq!(tree.root.children[0].events.rows, [["m"]]);
        // At the right of the column, however wide it is.
        let lines = nav.lines(&tree);
        assert_eq!(lines[1].drawn(10), "│      [2]");
        assert_eq!(lines[2].drawn(10), "│");
        // The column always has room for it, a space clear of the tree.
        assert!(nav.widest(&tree) >= "│ [2]".chars().count());
    }

    #[test]
    fn a_span_with_only_events_goes_between_collapsed_and_its_events() {
        // Its spans on show would be nothing on show, the same as collapsed.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1)", "   ", "   "]);
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
        // Right opens it as well, and left closes it.
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree).len(), 4);
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
    }

    #[test]
    fn with_shift_the_spans_inside_go_the_same_way() {
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        nav.expand(&tree, true, false);
        assert_eq!(
            cells(&nav, &tree),
            ["a (1)", "│", "│", "└─ b (1)", "   ", "   "]
        );
        nav.expand(&tree, true, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▸"]);
        // Collapsed inside, so opening `a` alone shows `b` collapsed.
        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
    }

    /// `b > c` inside both `a` and `x`, each with an event of its own.
    const ALIKE: &[&[&str]] = &[&["a", "b"], &["a", "b", "c"], &["x", "b"], &["x", "b", "c"]];

    #[test]
    fn alike_every_span_on_show_with_the_name_goes_as_the_selected_one() {
        // `a` and `x` are named otherwise, so are left as they were.
        let tree = windowed(ALIKE, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        assert_eq!(nav.expand(&tree, false, true), None);
        let b = ["└─ b (1)", "   │", "   │", "   └─ c (1) ▸"];
        assert_eq!(
            cells(&nav, &tree),
            [&["a ▾"], &b[..], &["x ▾"], &b[..]].concat()
        );
        assert_eq!(selected(&nav, &tree), "b");

        // With `all`, the spans inside each of them too.
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        nav.expand(&tree, true, true);
        let b = [
            "└─ b (1)",
            "   │",
            "   │",
            "   └─ c (1)",
            "      ",
            "      ",
        ];
        assert_eq!(
            cells(&nav, &tree),
            [&["a ▾"], &b[..], &["x ▾"], &b[..]].concat()
        );
    }

    #[test]
    fn alike_spans_outside_where_the_window_moves_to_are_left_as_they_were() {
        // They go out of sight as the window moves, so are not on screen to
        // see change. `c` has no events, so opening it moves the window.
        let tree = windowed(&[&["a", "b", "c", "d"], &["x", "b", "c", "d"]], None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "c");
        assert_eq!(
            nav.expand(&tree, false, true),
            Some(Shift::Into("a.0".to_owned()))
        );
        assert_eq!(nav.full, HashSet::from(["a.0 |> b.0 |> c.0".to_owned()]));
    }

    /// `a > b > c > d > e`, with `b2` beside `b`: each with an event of its
    /// own, and two levels past what is shown at once.
    const DEEPER: &[&[&str]] = &[
        &["a"],
        &["a", "b"],
        &["a", "b", "c"],
        &["a", "b", "c", "d"],
        &["a", "b", "c", "d", "e"],
        &["a", "b2"],
    ];

    /// The names of the spans `nav` has opened to their events, sorted.
    fn full(nav: &SpanNav) -> Vec<&str> {
        let mut names: Vec<&str> = nav
            .full
            .iter()
            .map(|path| path.rsplit(SPAN_SEPARATOR).next().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn with_shift_only_the_spans_on_show_go_the_same_way() {
        // `d` and `e` are past the deepest level, so are not on screen to
        // see change: they are left as they were, and are found so when the
        // window moves down to them.
        let tree = windowed(DEEPER, None);
        let mut nav = SpanNav::default();
        nav.expand(&tree, true, false);
        assert_eq!(full(&nav), ["a.0", "b.0", "b2.0", "c.0"]);
        // `c`'s events with them, but not its spans.
        assert_eq!(
            cells(&nav, &tree),
            [
                "a (1)",
                "│",
                "│",
                "├─ b (1)",
                "│  │",
                "│  │",
                "│  └─ c (1) ▸",
                "│     ",
                "│     ",
                "└─ b2 (1)",
                "   ",
                "   ",
            ]
        );
        nav.expand(&tree, true, false);
        assert_eq!(full(&nav), Vec::<&str>::new());
        assert!(nav.collapsed.iter().all(|path| !path.contains("d.0")));
    }

    #[test]
    fn with_shift_a_span_which_moves_the_window_puts_the_level_it_brings_on_show() {
        // Moving the window down a level shows `d` beneath `c`, but not `e`;
        // before it moves, `c` has nothing inside on show to go with it.
        let tree = windowed(DEEPER, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "c");
        assert_eq!(nav.expand(&tree, true, false), None);
        assert_eq!(full(&nav), ["c.0"]);
        assert_eq!(
            nav.expand(&tree, true, false),
            Some(Shift::Into("a.0".to_owned()))
        );
        assert_eq!(full(&nav), ["c.0", "d.0"]);
    }

    #[test]
    fn an_event_can_be_selected_and_expanding_it_closes_its_span() {
        // The events would be past reach of the panel otherwise: it scrolls
        // to keep the selection in sight.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        nav.expand(&tree, false, false);
        nav.step(&tree, Scroll::Down, 1);
        let lines = nav.lines(&tree);
        let line = &lines[nav.selected(&lines)];
        assert_eq!(line.event, Some(0));
        assert_eq!(line.row(), tree.root.children[0].events.rows[0]);

        nav.expand(&tree, false, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▸"]);
        assert_eq!(selected(&nav, &tree), "a");
    }

    #[test]
    fn the_selection_steps_over_the_gap_after_a_span_s_events() {
        // The gap has nothing to act on, and at the end of the tree there is
        // nothing past it to step on to.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        nav.expand(&tree, true, false);
        let at = |nav: &SpanNav| nav.selected(&nav.lines(&tree));
        select(&mut nav, &tree, "b");
        assert_eq!(at(&nav), 3);
        nav.step(&tree, Scroll::Up, 1);
        assert_eq!(at(&nav), 1);
        nav.step(&tree, Scroll::Down, 1);
        assert_eq!(at(&nav), 3);
        nav.step(&tree, Scroll::Down, 1);
        nav.step(&tree, Scroll::Down, 1);
        assert_eq!(at(&nav), 4);
    }

    #[test]
    fn a_line_no_longer_on_show_never_leaves_the_selection_on_a_gap() {
        // The selection falls back to the line it was on when its own goes,
        // which can be a gap now.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        nav.expand(&tree, true, false);
        nav.selected = None;
        nav.index = 2;
        assert!(nav.lines(&tree)[2].gap);
        assert_eq!(nav.selected(&nav.lines(&tree)), 1);
    }

    #[test]
    fn lines_are_counted_as_though_every_span_were_open() {
        // `d` and its event are behind `c`'s mark, and `b2`'s and `y`'s
        // events behind theirs, but they still count.
        let tree = windowed(DEEP, None);
        let nav = SpanNav::default();
        let ordinals: Vec<usize> = nav.lines(&tree).iter().map(|l| l.ordinal).collect();
        assert_eq!(ordinals, [0, 1, 2, 5, 7, 8]);
        assert_eq!(nav.total(&tree), 10);
    }

    #[test]
    fn a_span_counts_only_its_own_events_which_the_filter_leaves() {
        // `a`'s error is filtered out and `b`'s event is not `a`'s own, so
        // counting either would promise rows opening `a` does not show.
        let lines = [
            spanned(0, &["a"]),
            spanned(1, &["a"]),
            spanned(2, &["a"]).replace("INFO", "ERROR"),
            spanned(3, &["a", "b"]),
        ];
        let state = State {
            columns: vec![Column::Message],
            view: ViewMode::Spans,
            histogram: false,
            filter: Some(filter("level == info")),
            ..State::default()
        };
        let DataKind::Tree(tree) = Cache::new().render(&Model::from_lines(lines), &state).kind
        else {
            panic!("not a tree");
        };
        assert_eq!(cells(&SpanNav::default(), &tree), ["a (2) ▾", "└─ b (1) ▸"]);
    }

    #[test]
    fn a_span_the_side_bar_opens_is_opened_to_its_events() {
        // The side bar has only open and shut, and shut is collapsed.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        nav.follow(&tree, &fold(&["a.0"], None));
        assert_eq!(cells(&nav, &tree), ["a (1) ▸"]);
        nav.follow(&tree, &fold(&[], None));
        assert_eq!(cells(&nav, &tree), ["a (1)", "│", "│", "└─ b (1) ▸"]);
        assert_eq!(nav.fold(&tree).collapsed, HashSet::new());
    }

    #[test]
    fn left_steps_a_span_back_through_its_events_its_spans_and_collapsed() {
        // Under the root, since left on a collapsed span at the top goes up
        // to it rather than round.
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav {
            rooted: true,
            ..SpanNav::default()
        };
        select(&mut nav, &tree, "a");
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["<root> ▾", "└─ a (1) ▸"]);
        nav.collapse(&tree, false);
        assert_eq!(
            cells(&nav, &tree),
            ["<root> ▾", "└─ a (1)", "   │", "   │", "   └─ b (1) ▸"]
        );
        nav.collapse(&tree, false);
        assert_eq!(
            cells(&nav, &tree),
            ["<root> ▾", "└─ a (1) ▾", "   └─ b (1) ▸"]
        );
        // And with shift, `b` goes back with it.
        nav.expand(&tree, true, false);
        assert_eq!(
            cells(&nav, &tree),
            [
                "<root> ▾",
                "└─ a (1)",
                "   │",
                "   │",
                "   └─ b (1)",
                "      ",
                "      "
            ]
        );
        nav.collapse(&tree, true);
        assert_eq!(
            cells(&nav, &tree),
            ["<root> ▾", "└─ a (1) ▾", "   └─ b (1) ▸"]
        );
    }

    #[test]
    fn left_goes_back_from_events_to_collapsed_for_a_span_with_only_events() {
        let tree = windowed(NESTED, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "b");
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1)", "   ", "   "]);
        nav.collapse(&tree, false);
        assert_eq!(cells(&nav, &tree), ["a (1) ▾", "└─ b (1) ▸"]);
    }

    #[test]
    fn left_at_the_deepest_level_goes_between_collapsed_and_its_events() {
        // As a span without spans does: its spans are past what is drawn,
        // and the way down to them is right.
        let tree = windowed(DEEPER, None);
        let mut nav = SpanNav::default();
        select(&mut nav, &tree, "c");
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree)[2..4], ["│  └─ c (1) ▸", "│     "]);
        assert_eq!(nav.collapse(&tree, false), None);
        assert_eq!(cells(&nav, &tree)[2..4], ["│  └─ c (1) ▸", "└─ b2 (1) ▸"]);
    }
}
