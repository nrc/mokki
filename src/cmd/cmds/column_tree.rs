use std::{collections::HashMap, ops::Range};

use crate::{
    UserError,
    cmd::{
        Column,
        args::{ParsedArg, ParsedArgKind, Symbol, shown},
        cmds::{typed, typed_target},
        predicate::{Atom, Predicate},
    },
    data::{
        filter::span_path_prefix,
        model::{Model, id_prefix},
    },
    session::{
        Completion, History, Session, State, View,
        tree::{TreeSidebar, TreeSource, and_above, with_ancestors},
    },
};

/// One of the columns `navigate` lists the values of -- spans, files, targets
/// and threads -- and everything which differs between them.
pub(super) struct Axis {
    pub(super) column: Column,
    /// What goes between one level of a value and the next, or `None` for a
    /// flat list, drawn with no tree.
    pub(super) separator: Option<&'static str>,
    /// The line listed for the events with nothing in the column, if there is
    /// one: picking it asks for `!column`.
    pub(super) none: Option<NoneLine>,
    /// Every value of the column the events carry, without the levels above
    /// them. A flat list is drawn in this order; a tree is ordered by its
    /// levels.
    pub(super) values: fn(&Model) -> Vec<String>,
    /// The name and the id each value is drawn by, for values whose levels
    /// are ids rather than names: a span's path; see [`label`].
    pub(super) names: Option<fn(&Model) -> Names>,
    /// The literal a filter compares the column with to ask for a value
    /// listed.
    pub(super) literal: fn(&Model, &str) -> Atom,
    /// The value listed which a literal in a filter asks for, if it is one;
    /// the other way round from `literal`.
    pub(super) read: fn(&Atom) -> Option<String>,
    /// Whether a value can be typed as a module path -- words joined by `::`,
    /// unquoted -- as well as a word or a quoted string.
    pub(super) paths: bool,
    /// What the panel is called: `Targets`.
    pub(super) title: &'static str,
    /// What the values are, in the plural and lower case: `targets`.
    pub(super) noun: &'static str,
}

/// The literal for a column which holds text: the text.
pub(super) fn string_literal(_: &Model, value: &str) -> Atom {
    Atom::String(value.to_owned())
}

/// The text a literal for a column which holds text asks for. A number is
/// not one: it compares with no text, so `target == 7` asks for nothing.
pub(super) fn read_string(atom: &Atom) -> Option<String> {
    match atom {
        Atom::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// Each value of an [`Axis`] beside the name and the id it is drawn by; see
/// [`Axis::names`].
pub(super) type Names = HashMap<String, (String, String)>;

/// The line an [`Axis`] lists for the events with nothing in its column.
pub(super) struct NoneLine {
    pub(super) line: &'static str,
    /// Whether the model holds any such event, which is when it is listed.
    pub(super) any: fn(&Model) -> bool,
}

impl Axis {
    /// The line listed for the events with nothing in the column, if there is
    /// one.
    fn none_line(&self) -> Option<&'static str> {
        self.none.as_ref().map(|none| none.line)
    }

    /// The prefix an argument names, or `None` for one which names none.
    fn prefix(&self, arg: &ParsedArg) -> Option<String> {
        match &arg.kind {
            ParsedArgKind::Atom(a) if self.column == Column::Span => {
                Some(span_path_prefix(&a.text))
            }
            ParsedArgKind::Atom(a) => Some(a.text.clone()),
            ParsedArgKind::Path(p) if self.paths => Some(p.text()),
            _ => None,
        }
    }

    /// A value as it has to be typed to be one argument.
    fn typed(&self, value: &str) -> String {
        match self.paths {
            true => typed_target(value),
            false => typed(value),
        }
    }
}

/// What the side bars of `navigate` list: every value of a
/// column which starts with the prefix, and every level above one in a tree,
/// and what picking one does to the filter.
///
/// The list is taken from the model on every refresh rather than once as the
/// side bar opens, since the input can grow a new value under it.
struct ColumnTree {
    axis: &'static Axis,
    prefix: Option<String>,
    /// The values in the filter, as of the last refresh; see [`filtered`].
    filtered: Vec<String>,
    /// The axis's `names`, as of the last refresh.
    names: Names,
}

/// Open `axis`'s side bar, for `navigate`: its one argument after the tree,
/// which it can do without, is the prefix of the values to list.
pub(super) fn open(
    session: &mut Session,
    args: &[ParsedArg],
    axis: &'static Axis,
) -> Result<(), UserError> {
    let prefix = match args.first() {
        None => None,
        Some(arg) => Some(
            axis.prefix(arg)
                .ok_or_else(|| arg.error(format!("Unexpected argument: {arg}")))?,
        ),
    };
    if let Some(a) = args.get(1) {
        return Err(a.error(format!("Unexpected argument: {a}")));
    }

    session
        .view_state
        .show_sidebar(Box::new(TreeSidebar::new(ColumnTree {
            axis,
            prefix,
            filtered: Vec::new(),
            names: HashMap::new(),
        })));
    Ok(())
}

/// `values` and every level above one, with the levels ordered as
/// [`with_ancestors`] orders them -- or, with no separator, `values` as they
/// are.
fn tree_of(values: Vec<String>, separator: Option<&str>) -> Vec<String> {
    let Some(separator) = separator else {
        return values;
    };
    let mut paths = with_ancestors(&values, separator);
    // An absolute path's first level is empty, and a line with nothing on
    // it is nothing to pick: without it, `/a` is a root of its own.
    paths.retain(|p| !p.is_empty() || values.contains(p));
    paths
}

/// The values the prefix argument for `axis` could be finished as: those it
/// begins, each typed as one argument.
///
/// The argument is a prefix rather than a whole value, but a whole value is
/// still the likeliest thing to want there, and a path is long to type.
pub(super) fn complete(
    model: &Model,
    axis: &Axis,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    if index > 0 {
        return Completion::None;
    }
    let typed_so_far = match arg {
        None => String::new(),
        Some(arg) => match axis.prefix(arg) {
            Some(prefix) => prefix,
            None => return Completion::None,
        },
    };

    (axis.values)(model)
        .iter()
        .filter(|v| v.starts_with(&typed_so_far))
        .map(|v| format!("{} ", axis.typed(v)))
        .collect::<Vec<_>>()
        .into()
}

impl TreeSource for ColumnTree {
    fn separator(&self) -> Option<&str> {
        self.axis.separator
    }

    fn command(&self) -> &'static str {
        "navigate"
    }

    fn title(&self) -> String {
        match &self.prefix {
            None => self.axis.title.to_owned(),
            Some(prefix) => format!("{} `{}`...", self.axis.title, shown(prefix)),
        }
    }

    /// An input still starting up looks like this, so it has to read as an
    /// answer rather than as a panel which failed to fill.
    fn empty(&self) -> String {
        match &self.prefix {
            None => format!("No {}.", self.axis.noun),
            Some(prefix) => format!("No {} starting with `{}`.", self.axis.noun, shown(prefix)),
        }
    }

    /// The values are marked from the filter on the screen, rather than the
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
            .map(|f| filtered(f, self.axis))
            .unwrap_or_default();
        self.names = self
            .axis
            .names
            .map(|names| names(model))
            .unwrap_or_default();

        // The line for no value first, and then the tree.
        let mut paths = Vec::new();
        if let Some(none) = &self.axis.none
            && (none.any)(model)
        {
            paths.push(none.line.to_owned());
        }
        paths.extend(tree_of((self.axis.values)(model), self.axis.separator));

        let prefix = self.prefix.as_deref().unwrap_or("");
        paths.retain(|p| p.starts_with(prefix));
        paths
    }

    fn is_marked(&self, path: &str) -> bool {
        self.filtered.iter().any(|t| t == path)
    }

    fn pick(&mut self, path: &str, parent: bool, session: &mut Session, view: &dyn View) {
        // Toggled against the state on the screen, which is the one a line
        // runs from -- in the middle of a walk through the history too.
        let filter = toggle(
            session.state.filter.clone(),
            self.axis,
            &session.model,
            path,
            parent,
        );
        // Run as a line rather than set directly, so that it is a frame in
        // the history like any other filter, and saved.
        let line = match filter {
            Some(filter) => format!("filter {filter}"),
            None => "filter".to_owned(),
        };
        session.handle_input(&line, view);
    }

    fn lists_spans(&self) -> bool {
        self.axis.column == Column::Span
    }

    /// A span is drawn by its name and not its id. One a prefix left at the
    /// top is drawn with the levels above it, whose names go in front.
    fn label(&self, path: &str, last: &str) -> (String, Vec<Range<usize>>) {
        let (Some((name, id)), Some(separator)) = (self.names.get(path), self.axis.separator)
        else {
            return (shown(last), Vec::new());
        };
        let mut above: Vec<&str> = and_above(path, separator)
            .skip(1)
            .take(last.matches(separator).count())
            .map(|p| self.names.get(p).map_or(p, |(name, _)| name.as_str()))
            .collect();
        above.reverse();
        let above: String = above
            .iter()
            .map(|n| format!("{}{separator}", shown(n)))
            .collect();
        let (name, bold) = label(id, name);
        let at = above.chars().count();
        (
            above + &name,
            std::iter::once(at + bold.start..at + bold.end).collect(),
        )
    }
}

/// What is drawn for a span with this id and name, and the characters of it
/// in bold: the name, with the start of it which is the id in bold, or with
/// the id in bold in brackets after it where it is drawn with its number -- as
/// `fields by event` draws the id of a group.
fn label(id: &str, name: &str) -> (String, Range<usize>) {
    let id_is_prefix = id == id_prefix(name);
    // Written out a character at a time, so the id written out is the start
    // of the name written out -- and a newline in either is not a second
    // line of the side bar.
    let (id, name) = (shown(id), shown(name));
    if id_is_prefix {
        return (name, 0..id.chars().count());
    }
    let at = name.chars().count() + 2;
    let bold = at..at + id.chars().count();
    (format!("{name} [{id}]"), bold)
}

/// `column == "name"`, `"name" == column` or `column >>> "name"`: the value it
/// names, if it is one of those. `!column` is the axis's line for no value,
/// where it has one.
///
/// `"name" >>> column` is not one: it asks for the values `name` starts with,
/// not the ones starting with it. Nor is `>>>` in a flat list, which has no
/// levels for it to take in.
fn value_of(predicate: &Predicate, axis: &Axis) -> Option<String> {
    let is_column =
        |p: &Predicate| matches!(p, Predicate::Atom(Atom::Column(c)) if *c == axis.column);
    match predicate {
        Predicate::Not(p) if is_column(p) => Some(axis.none_line()?.to_owned()),
        Predicate::Binary(lhs, op, rhs) => match (&**lhs, op, &**rhs) {
            (c, Symbol::EqEq, Predicate::Atom(a)) | (Predicate::Atom(a), Symbol::EqEq, c)
                if is_column(c) =>
            {
                (axis.read)(a)
            }
            (c, Symbol::StartsWith, Predicate::Atom(a))
                if is_column(c) && axis.separator.is_some() =>
            {
                (axis.read)(a)
            }
            _ => None,
        },
        _ => None,
    }
}

/// The values a predicate ORs together, if that is all it does --
/// `target == a | target >>> b`, or a single `target == a` -- each beside the
/// part of it which asks for it.
fn disjunction_of<'a>(
    predicate: &'a Predicate,
    axis: &Axis,
) -> Option<Vec<(&'a Predicate, String)>> {
    match predicate {
        Predicate::Binary(lhs, Symbol::Or, rhs) => {
            let mut values = disjunction_of(lhs, axis)?;
            values.extend(disjunction_of(rhs, axis)?);
            Some(values)
        }
        _ => Some(vec![(predicate, value_of(predicate, axis)?)]),
    }
}

/// The parts of the filter's top-level conjunction: `a & (b & c)` is `a`,
/// `b` and `c`.
pub(super) fn conjuncts(predicate: &Predicate) -> Vec<&Predicate> {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            let mut parts = conjuncts(lhs);
            parts.extend(conjuncts(rhs));
            parts
        }
        _ => vec![predicate],
    }
}

/// The values of the column the filter holds the events to: every value in a
/// disjunction of them in the top-level conjunction, whether it asks for the
/// value or for everything starting with it.
///
/// Only there, since that is the only place a value is sure to narrow the
/// table to itself -- `level == warn | target == a` shows the events of every
/// target, and `!(target == a)` the events of all but one.
fn filtered(filter: &Predicate, axis: &Axis) -> Vec<String> {
    conjuncts(filter)
        .into_iter()
        .filter_map(|p| disjunction_of(p, axis))
        .flatten()
        .map(|(_, t)| t)
        .collect()
}

/// `column == literal` or `column >>> literal` -- or, for [`Symbol::Not`],
/// `!column`, which `value` is the axis's line for.
fn value_is(axis: &Axis, model: &Model, op: Symbol, value: &str) -> Predicate {
    let column = Box::new(Predicate::Atom(Atom::Column(axis.column.clone())));
    match op {
        Symbol::Not => Predicate::Not(column),
        op => Predicate::Binary(
            column,
            op,
            Box::new(Predicate::Atom((axis.literal)(model, value))),
        ),
    }
}

/// Whether `path` is inside `parent`, however deep; never, in a flat list.
///
/// A level at a time rather than by the text: `app::dbx` starts with
/// `app::db` and is not inside it.
fn is_inside(path: &str, parent: &str, separator: Option<&str>) -> bool {
    separator.is_some_and(|separator| {
        path.strip_prefix(parent)
            .is_some_and(|rest| rest.starts_with(separator))
    })
}

/// The filter with `value` put into it, or taken out of it if it is there
/// already.
///
/// Taken out of every disjunction of values of the column in the top-level
/// conjunction, and a disjunction left with nothing in it goes altogether. Put
/// into the first of them, so that the values picked are ORed together -- or,
/// where there is none, ANDed onto the end of the filter as a disjunction of
/// its own.
///
/// A `parent` -- a value with others listed inside it -- goes in as
/// `column >>> "value"`, to take them all in, and takes out the values inside
/// it the filter held, since they are in it already. Taken out, it is taken
/// out like any other. Put in, parent or not, it takes out the levels above
/// it. The axis's line for no value goes in as `!column`.
///
/// Everything else in the filter is left as it was written.
fn toggle(
    filter: Option<Predicate>,
    axis: &Axis,
    model: &Model,
    value: &str,
    parent: bool,
) -> Option<Predicate> {
    let op = match parent {
        _ if axis.none_line() == Some(value) => Symbol::Not,
        true => Symbol::StartsWith,
        false => Symbol::EqEq,
    };
    let Some(filter) = filter else {
        return Some(value_is(axis, model, op, value));
    };
    if filtered(&filter, axis).iter().any(|t| t == value) {
        return remove(filter, axis, &|t| t == value);
    }

    // A level above it would take it in along with everything else in that
    // level, so it goes: the pick is for this value, not its neighbours.
    let separator = axis.separator;
    let filter = remove(filter, axis, &|t| {
        is_inside(value, t, separator) || (parent && is_inside(t, value, separator))
    });
    let Some(filter) = filter else {
        return Some(value_is(axis, model, op, value));
    };
    let mut added = false;
    let filter = add(
        filter,
        axis,
        &value_is(axis, model, op.clone(), value),
        &mut added,
    );
    Some(match added {
        true => filter,
        false => Predicate::Binary(
            Box::new(filter),
            Symbol::And,
            Box::new(value_is(axis, model, op, value)),
        ),
    })
}

/// The values `taken` picks out of each disjunction of values of the column in
/// the conjunction; `None` where nothing is left.
///
/// What is kept is kept as it was written, and ORed left to right as the
/// parser reads a chain of them.
fn remove(predicate: Predicate, axis: &Axis, taken: &dyn Fn(&str) -> bool) -> Option<Predicate> {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            match (remove(*lhs, axis, taken), remove(*rhs, axis, taken)) {
                (Some(lhs), Some(rhs)) => {
                    Some(Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs)))
                }
                (one, None) | (None, one) => one,
            }
        }
        predicate => match disjunction_of(&predicate, axis) {
            Some(values) if values.iter().any(|(_, t)| taken(t)) => values
                .into_iter()
                .filter(|(_, t)| !taken(t))
                .map(|(p, _)| p.clone())
                .reduce(|lhs, rhs| Predicate::Binary(Box::new(lhs), Symbol::Or, Box::new(rhs))),
            _ => Some(predicate),
        },
    }
}

/// `value` ORed onto the first disjunction of values of the column in the
/// conjunction, with `added` set if there was one.
fn add(predicate: Predicate, axis: &Axis, value: &Predicate, added: &mut bool) -> Predicate {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            let lhs = add(*lhs, axis, value, added);
            let rhs = add(*rhs, axis, value, added);
            Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs))
        }
        predicate if !*added && disjunction_of(&predicate, axis).is_some() => {
            *added = true;
            Predicate::Binary(Box::new(predicate), Symbol::Or, Box::new(value.clone()))
        }
        predicate => predicate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::{
        args::parse_args,
        cmds::navigate::{FILES, SPANS, TARGETS, THREADS},
    };

    /// A predicate as a line reads it.
    fn predicate(input: &str) -> Predicate {
        Predicate::parse(&parse_args(input).unwrap(), &Model::new()).unwrap()
    }

    /// The filter `toggle` leaves for a target, written back out as a line.
    fn toggled(filter: &str, target: &str) -> String {
        toggled_as(filter, target, false)
    }

    /// The filter `toggle` leaves for a target with others inside it.
    fn toggled_parent(filter: &str, target: &str) -> String {
        toggled_as(filter, target, true)
    }

    fn toggled_as(filter: &str, target: &str, parent: bool) -> String {
        let filter = (!filter.is_empty()).then(|| predicate(filter));
        toggle(filter, &TARGETS, &Model::new(), target, parent)
            .map_or(String::new(), |p| p.to_string())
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
    fn only_the_column_and_separator_of_the_tree_are_touched() {
        // A file picked beside a target is ANDed with it: the two lists are
        // two different questions about the event.
        let filter = Some(predicate(r#"target == "a::b" | filename >>> "a""#));
        let toggled = toggle(filter, &FILES, &Model::new(), "a/b.rs", false).unwrap();
        assert_eq!(
            toggled.to_string(),
            r#"((target == "a::b") | (filename >>> "a")) & (filename == "a/b.rs")"#
        );
        // `a` is above `a/b.rs` by `/`, and not by `::`.
        let filter = Some(predicate(r#"filename >>> "a" & filename >>> "a::b""#));
        let toggled = toggle(filter, &FILES, &Model::new(), "a/b.rs", false).unwrap();
        assert_eq!(
            toggled.to_string(),
            r#"(filename >>> "a::b") | (filename == "a/b.rs")"#
        );
    }

    #[test]
    fn a_toggled_filter_reads_back_as_itself() {
        // It is run as a line, so what it writes has to parse to the filter it
        // was written from -- a value with a quote in it included.
        for value in [
            "a",
            "app::db",
            "it's",
            "a b",
            "/a/b.rs",
            "a |> b",
            "<no span>",
        ] {
            for parent in [false, true] {
                for axis in [&TARGETS, &FILES, &SPANS, &THREADS] {
                    let filter =
                        toggle(Some(predicate("level")), axis, &Model::new(), value, parent)
                            .unwrap();
                    assert_eq!(predicate(&filter.to_string()), filter, "{value}");
                }
            }
        }
    }
}
