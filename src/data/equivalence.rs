//! Field names which `columns eq` and `columns pr` say are one field, so that
//! logs which spell a field differently -- `user` here, `user_id` there,
//! `req.user` in a third -- can be read through one column.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::data::model::Value;

/// The equivalences and projections as they were declared, and the classes of
/// names they put together.
///
/// Two names are equivalent where, with a projection taken off the front of
/// each, they are the same name or in the same class. Taking projections off
/// before the classes are built is what makes the relation transitive across
/// both kinds: with `pr req` and `eq req.user == user_id`, `user` and `user_id`
/// are one field too.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(from = "Declared")]
pub struct Equivalences {
    pairs: Vec<(String, String)>,
    projections: Vec<String>,
    /// Worked out from the two lists whenever either changes, rather than for
    /// every field of every event read.
    ///
    /// Each name in a class is in the order it was first declared, which is
    /// the order a field missing its strict name is looked for in.
    #[serde(skip_serializing)]
    classes: Vec<Vec<String>>,
}

/// What the session file holds of [`Equivalences`]: the classes are worked
/// out again as it is read.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Declared {
    pairs: Vec<(String, String)>,
    projections: Vec<String>,
}

impl From<Declared> for Equivalences {
    fn from(declared: Declared) -> Self {
        let mut equivalences = Equivalences {
            pairs: declared.pairs,
            projections: declared.projections,
            classes: Vec::new(),
        };
        equivalences.resolve();
        equivalences
    }
}

/// Where a name stands among the equivalences: in a class, by its index, or
/// on its own.
#[derive(PartialEq)]
enum Key<'a> {
    Class(usize),
    Name(&'a str),
}

impl Equivalences {
    pub fn is_empty(&self) -> bool {
        self.pairs.is_empty() && self.projections.is_empty()
    }

    /// Say `a` and `b` are one field, unless they already are.
    pub fn add_pair(&mut self, a: String, b: String) -> Result<(), String> {
        if self.key(&a) == self.key(&b) {
            return Err(format!("`{a}` and `{b}` are already equivalent"));
        }
        self.pairs.push((a, b));
        self.resolve();
        Ok(())
    }

    /// Say `STRUCT.f` and `f` are one field for every `f`.
    pub fn add_projection(&mut self, name: String) -> Result<(), String> {
        if self.projections.contains(&name) {
            return Err(format!("`{name}` is already projected"));
        }
        self.projections.push(name);
        self.resolve();
        Ok(())
    }

    pub fn clear_pairs(&mut self) {
        self.pairs.clear();
        self.resolve();
    }

    pub fn clear_projections(&mut self) {
        self.projections.clear();
        self.resolve();
    }

    /// The field `name` out of an event's or a span's fields, or failing that
    /// the field equivalent to it which comes first: by its place in its
    /// class, then unprojected before projected, and projections in the order
    /// they were declared.
    pub(super) fn field<'a>(
        &self,
        fields: &'a Result<Vec<(String, Value)>, String>,
        name: &str,
    ) -> Option<&'a Value> {
        let fields = fields.as_ref().ok()?;
        let strict = fields.iter().find(|(f, _)| f == name).map(|(_, v)| v);
        if strict.is_some() || self.is_empty() {
            return strict;
        }

        let key = self.key(name);
        fields
            .iter()
            .filter_map(|(f, v)| Some((self.rank(f, &key)?, v)))
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, v)| v)
    }

    /// Where `name` comes among the names equivalent to `key`, if it is one.
    fn rank(&self, name: &str, key: &Key) -> Option<(usize, usize)> {
        let (base, projection) = self.strip(name);
        let place = match *key {
            Key::Class(i) => self.classes[i].iter().position(|m| m == base)?,
            Key::Name(n) => (n == base).then_some(0)?,
        };
        Some((place, projection))
    }

    fn key<'a>(&self, name: &'a str) -> Key<'a> {
        let base = self.strip(name).0;
        match self
            .classes
            .iter()
            .position(|c| c.iter().any(|m| m == base))
        {
            Some(i) => Key::Class(i),
            None => Key::Name(base),
        }
    }

    /// `name` with the longest projection it starts with taken off, and which
    /// projection that was, counted from one; nought for none.
    ///
    /// The longest, so that with `pr a` and `pr a.b`, `a.b.c` is `c`.
    fn strip<'a>(&self, name: &'a str) -> (&'a str, usize) {
        self.projections
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let rest = name.strip_prefix(p.as_str())?.strip_prefix('.')?;
                (!rest.is_empty()).then_some((rest, i + 1, p.len()))
            })
            .max_by_key(|(.., len)| *len)
            .map_or((name, 0), |(rest, i, _)| (rest, i))
    }

    /// Build the classes from the pairs, as the projections leave them.
    fn resolve(&mut self) {
        let mut classes: Vec<Vec<String>> = Vec::new();
        for (a, b) in &self.pairs {
            let (a, b) = (self.strip(a).0, self.strip(b).0);
            let find = |classes: &[Vec<String>], n: &str| {
                classes.iter().position(|c| c.iter().any(|m| m == n))
            };
            match (find(&classes, a), find(&classes, b)) {
                (Some(i), Some(j)) if i != j => {
                    // The later class joins the earlier, so its names stay
                    // after those declared before them.
                    let later = classes.remove(i.max(j));
                    classes[i.min(j)].extend(later);
                }
                (Some(_), Some(_)) => {}
                (Some(i), None) => classes[i].push(b.to_owned()),
                (None, Some(j)) => classes[j].push(a.to_owned()),
                (None, None) if a != b => classes.push(vec![a.to_owned(), b.to_owned()]),
                (None, None) => {}
            }
        }
        self.classes = classes;
    }
}

/// As `show` writes them: `equivalent: a == b, c == d; projected: s, t`.
impl fmt::Display for Equivalences {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts = Vec::new();
        if !self.pairs.is_empty() {
            let pairs: Vec<String> = self
                .pairs
                .iter()
                .map(|(a, b)| format!("{a} == {b}"))
                .collect();
            parts.push(format!("equivalent: {}", pairs.join(", ")));
        }
        if !self.projections.is_empty() {
            parts.push(format!("projected: {}", self.projections.join(", ")));
        }
        f.write_str(&parts.join("; "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn equivalences(pairs: &[(&str, &str)], projections: &[&str]) -> Equivalences {
        let mut e = Equivalences::default();
        for p in projections {
            e.add_projection(p.to_string()).unwrap();
        }
        for (a, b) in pairs {
            e.add_pair(a.to_string(), b.to_string()).unwrap();
        }
        e
    }

    fn fields(names: &[&str]) -> Result<Vec<(String, Value)>, String> {
        Ok(names
            .iter()
            .map(|n| (n.to_string(), Value::String(n.to_string())))
            .collect())
    }

    /// The name of the field `name` reads among `present`.
    fn read(e: &Equivalences, present: &[&str], name: &str) -> Option<String> {
        e.field(&fields(present), name).map(ToString::to_string)
    }

    #[test]
    fn the_strict_name_is_read_before_an_equivalent_one() {
        let e = equivalences(&[("a", "b")], &[]);
        assert_eq!(read(&e, &["b", "a"], "a").as_deref(), Some("a"));
        assert_eq!(read(&e, &["b"], "a").as_deref(), Some("b"));
        assert_eq!(read(&e, &["a"], "b").as_deref(), Some("a"));
        assert_eq!(read(&e, &["c"], "a"), None);
    }

    #[test]
    fn equivalence_is_transitive_and_read_in_the_order_declared() {
        // `c` is only ever named beside `b`, but is still a spelling of `a`;
        // and where an event has two spellings, neither of them strict, the
        // one declared first wins whatever order the event wrote them in.
        let e = equivalences(&[("a", "b"), ("b", "c")], &[]);
        assert_eq!(read(&e, &["c"], "a").as_deref(), Some("c"));
        assert_eq!(read(&e, &["c", "b"], "a").as_deref(), Some("b"));
        // Joining two classes keeps the earlier one's names first.
        let e = equivalences(&[("a", "b"), ("x", "y"), ("y", "b")], &[]);
        assert_eq!(read(&e, &["x", "b"], "a").as_deref(), Some("b"));
    }

    #[test]
    fn a_projection_works_both_ways() {
        let e = equivalences(&[], &["req"]);
        assert_eq!(read(&e, &["req.id"], "id").as_deref(), Some("req.id"));
        assert_eq!(read(&e, &["id"], "req.id").as_deref(), Some("id"));
        // `req` alone is the struct, not a field projected out of it.
        assert_eq!(read(&e, &["req."], ""), None);
        assert_eq!(read(&e, &["other.id"], "id"), None);
    }

    #[test]
    fn projections_and_equivalences_compose() {
        // Declared in either order: the classes are built after the
        // projections are taken off.
        let e = equivalences(&[("req.user", "user_id")], &["req"]);
        assert_eq!(read(&e, &["user"], "user_id").as_deref(), Some("user"));
        let mut e = equivalences(&[("req.user", "user_id")], &[]);
        e.add_projection("req".to_owned()).unwrap();
        assert_eq!(
            read(&e, &["req.user_id"], "user").as_deref(),
            Some("req.user_id")
        );
    }

    #[test]
    fn declaring_what_is_already_so_is_an_error() {
        // The session puts its state back after an error, so the user is told
        // the line did nothing rather than left wondering.
        let mut e = equivalences(&[("a", "b"), ("b", "c")], &["s"]);
        assert!(e.add_pair("c".to_owned(), "a".to_owned()).is_err());
        assert!(e.add_pair("s.a".to_owned(), "b".to_owned()).is_err());
        assert!(e.add_projection("s".to_owned()).is_err());
    }

    #[test]
    fn the_classes_are_rebuilt_when_read_back_from_a_session_file() {
        let e = equivalences(&[("a", "b")], &["s"]);
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(serde_json::from_str::<Equivalences>(&json).unwrap(), e);
    }
}
