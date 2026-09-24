use crate::{
    cmd::{
        Column,
        args::{Symbol, shown},
        predicate::{Atom, Predicate},
    },
    data::model::Model,
    session::{
        History, Session, State, View,
        tree::{TreeSource, with_ancestors},
    },
};

/// What the side bars of `targets` and `dirs` list: every value of a column
/// which starts with the prefix, and every level above one, and what picking
/// one does to the filter.
///
/// The list is taken from the model on every refresh rather than once as the
/// side bar opens, since the input can grow a new value under it.
pub(super) struct ColumnTree {
    column: Column,
    separator: &'static str,
    /// What the panel is called: `Targets`.
    title: &'static str,
    /// What the values are, in the plural and lower case: `targets`.
    noun: &'static str,
    /// Every value of the column the events carry.
    values: fn(&Model) -> Vec<String>,
    prefix: Option<String>,
    /// The values in the filter, as of the last refresh; see [`filtered`].
    filtered: Vec<String>,
}

impl ColumnTree {
    pub(super) fn new(
        column: Column,
        separator: &'static str,
        title: &'static str,
        noun: &'static str,
        values: fn(&Model) -> Vec<String>,
        prefix: Option<String>,
    ) -> Self {
        ColumnTree {
            column,
            separator,
            title,
            noun,
            values,
            prefix,
            filtered: Vec::new(),
        }
    }
}

impl TreeSource for ColumnTree {
    fn separator(&self) -> &str {
        self.separator
    }

    fn title(&self) -> String {
        match &self.prefix {
            None => self.title.to_owned(),
            Some(prefix) => format!("{} `{}`...", self.title, shown(prefix)),
        }
    }

    /// An input still starting up looks like this, so it has to read as an
    /// answer rather than as a panel which failed to fill.
    fn empty(&self) -> String {
        match &self.prefix {
            None => format!("No {}.", self.noun),
            Some(prefix) => format!("No {} starting with `{}`.", self.noun, shown(prefix)),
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
            .map(|f| filtered(f, &self.column))
            .unwrap_or_default();
        let prefix = self.prefix.as_deref().unwrap_or("");
        let values = (self.values)(model);
        let mut paths = with_ancestors(&values, self.separator);
        // An absolute path's first level is empty, and a line with nothing on
        // it is nothing to pick: without it, `/a` is a root of its own.
        paths.retain(|p| p.starts_with(prefix) && (!p.is_empty() || values.contains(p)));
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
            &self.column,
            self.separator,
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
}

/// `column == "name"`, `"name" == column` or `column >>> "name"`: the value it
/// names and how, if it is one of those.
///
/// `"name" >>> column` is not one: it asks for the values `name` starts with,
/// not the ones starting with it.
fn value_of<'a>(predicate: &'a Predicate, column: &Column) -> Option<(Symbol, &'a str)> {
    let Predicate::Binary(lhs, op, rhs) = predicate else {
        return None;
    };
    match (&**lhs, op, &**rhs) {
        (
            Predicate::Atom(Atom::Column(c)),
            Symbol::EqEq | Symbol::StartsWith,
            Predicate::Atom(Atom::String(s)),
        )
        | (Predicate::Atom(Atom::String(s)), Symbol::EqEq, Predicate::Atom(Atom::Column(c)))
            if c == column =>
        {
            Some((op.clone(), s))
        }
        _ => None,
    }
}

/// The values a predicate ORs together, if that is all it does:
/// `target == a | target >>> b`, or a single `target == a`.
fn disjunction_of<'a>(predicate: &'a Predicate, column: &Column) -> Option<Vec<(Symbol, &'a str)>> {
    match predicate {
        Predicate::Binary(lhs, Symbol::Or, rhs) => {
            let mut values = disjunction_of(lhs, column)?;
            values.extend(disjunction_of(rhs, column)?);
            Some(values)
        }
        _ => Some(vec![value_of(predicate, column)?]),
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

/// The values of `column` the filter holds the events to: every value in a
/// disjunction of them in the top-level conjunction, whether it asks for the
/// value or for everything starting with it.
///
/// Only there, since that is the only place a value is sure to narrow the
/// table to itself -- `level == warn | target == a` shows the events of every
/// target, and `!(target == a)` the events of all but one.
fn filtered(filter: &Predicate, column: &Column) -> Vec<String> {
    conjuncts(filter)
        .into_iter()
        .filter_map(|p| disjunction_of(p, column))
        .flatten()
        .map(|(_, t)| t.to_owned())
        .collect()
}

/// `column == "value"`, or `column >>> "value"`.
fn value_is(column: &Column, op: Symbol, value: &str) -> Predicate {
    Predicate::Binary(
        Box::new(Predicate::Atom(Atom::Column(column.clone()))),
        op,
        Box::new(Predicate::Atom(Atom::String(value.to_owned()))),
    )
}

/// Whether `path` is inside `parent`, however deep.
///
/// A level at a time rather than by the text: `app::dbx` starts with
/// `app::db` and is not inside it.
fn is_inside(path: &str, parent: &str, separator: &str) -> bool {
    path.strip_prefix(parent)
        .is_some_and(|rest| rest.starts_with(separator))
}

/// The filter with `value` put into it, or taken out of it if it is there
/// already.
///
/// Taken out of every disjunction of values of `column` in the top-level
/// conjunction, and a disjunction left with nothing in it goes altogether. Put
/// into the first of them, so that the values picked are ORed together -- or,
/// where there is none, ANDed onto the end of the filter as a disjunction of
/// its own.
///
/// A `parent` -- a value with others listed inside it -- goes in as
/// `column >>> "value"`, to take them all in, and takes out the values inside
/// it the filter held, since they are in it already. Taken out, it is taken
/// out like any other. Put in, parent or not, it takes out the levels above
/// it.
///
/// Everything else in the filter is left as it was written.
fn toggle(
    filter: Option<Predicate>,
    column: &Column,
    separator: &str,
    value: &str,
    parent: bool,
) -> Option<Predicate> {
    let op = match parent {
        true => Symbol::StartsWith,
        false => Symbol::EqEq,
    };
    let Some(filter) = filter else {
        return Some(value_is(column, op, value));
    };
    if filtered(&filter, column).iter().any(|t| t == value) {
        return remove(filter, column, &|t| t == value);
    }

    // A level above it would take it in along with everything else in that
    // level, so it goes: the pick is for this value, not its neighbours.
    let filter = remove(filter, column, &|t| {
        is_inside(value, t, separator) || (parent && is_inside(t, value, separator))
    });
    let Some(filter) = filter else {
        return Some(value_is(column, op, value));
    };
    let mut added = false;
    let filter = add(filter, column, &op, value, &mut added);
    Some(match added {
        true => filter,
        false => Predicate::Binary(
            Box::new(filter),
            Symbol::And,
            Box::new(value_is(column, op, value)),
        ),
    })
}

/// A disjunction of values rebuilt from its values, ORed left to right as the
/// parser reads a chain of them; `None` for no values at all.
fn disjunction(column: &Column, values: &[(Symbol, &str)]) -> Option<Predicate> {
    values
        .iter()
        .map(|(op, t)| value_is(column, op.clone(), t))
        .reduce(|lhs, rhs| Predicate::Binary(Box::new(lhs), Symbol::Or, Box::new(rhs)))
}

/// The values `taken` picks out of each disjunction of values of `column` in
/// the conjunction; `None` where nothing is left.
fn remove(
    predicate: Predicate,
    column: &Column,
    taken: &dyn Fn(&str) -> bool,
) -> Option<Predicate> {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            match (remove(*lhs, column, taken), remove(*rhs, column, taken)) {
                (Some(lhs), Some(rhs)) => {
                    Some(Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs)))
                }
                (one, None) | (None, one) => one,
            }
        }
        predicate => match disjunction_of(&predicate, column) {
            Some(values) if values.iter().any(|(_, t)| taken(t)) => {
                let kept: Vec<(Symbol, &str)> =
                    values.into_iter().filter(|(_, t)| !taken(t)).collect();
                disjunction(column, &kept)
            }
            _ => Some(predicate),
        },
    }
}

/// `value` ORed onto the first disjunction of values of `column` in the
/// conjunction, with `added` set if there was one.
fn add(
    predicate: Predicate,
    column: &Column,
    op: &Symbol,
    value: &str,
    added: &mut bool,
) -> Predicate {
    match predicate {
        Predicate::Binary(lhs, Symbol::And, rhs) => {
            let lhs = add(*lhs, column, op, value, added);
            let rhs = add(*rhs, column, op, value, added);
            Predicate::Binary(Box::new(lhs), Symbol::And, Box::new(rhs))
        }
        predicate if !*added && disjunction_of(&predicate, column).is_some() => {
            *added = true;
            Predicate::Binary(
                Box::new(predicate),
                Symbol::Or,
                Box::new(value_is(column, op.clone(), value)),
            )
        }
        predicate => predicate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;

    /// A predicate as a line reads it.
    fn predicate(input: &str) -> Predicate {
        Predicate::parse(&parse_args(input).unwrap()).unwrap()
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
        toggle(filter, &Column::Target, "::", target, parent)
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
        let toggled = toggle(filter, &Column::Filename, "/", "a/b.rs", false).unwrap();
        assert_eq!(
            toggled.to_string(),
            r#"((target == "a::b") | (filename >>> "a")) & (filename == "a/b.rs")"#
        );
        // `a` is above `a/b.rs` by `/`, and not by `::`.
        let filter = Some(predicate(r#"filename >>> "a" & filename >>> "a::b""#));
        let toggled = toggle(filter, &Column::Filename, "/", "a/b.rs", false).unwrap();
        assert_eq!(
            toggled.to_string(),
            r#"(filename >>> "a::b") | (filename == "a/b.rs")"#
        );
    }

    #[test]
    fn a_toggled_filter_reads_back_as_itself() {
        // It is run as a line, so what it writes has to parse to the filter it
        // was written from -- a value with a quote in it included.
        for value in ["a", "app::db", "it's", "a b", "/a/b.rs"] {
            for parent in [false, true] {
                for (column, separator) in [(Column::Target, "::"), (Column::Filename, "/")] {
                    let filter =
                        toggle(Some(predicate("level")), &column, separator, value, parent)
                            .unwrap();
                    assert_eq!(predicate(&filter.to_string()), filter, "{value}");
                }
            }
        }
    }
}
