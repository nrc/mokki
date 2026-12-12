use std::{
    fmt,
    hash::{Hash, Hasher},
};

use serde::{Deserialize, Serialize};

use crate::{
    UserError,
    cmd::{
        Column,
        args::{self, ParsedArg, ParsedArgKind, Symbol, is_range, is_symbol},
        cmds::{Named, read_columns},
        column_text, quote,
    },
    data::{
        filter::span_path,
        json::Level,
        model::{Model, parse_timestamp},
        number::Number,
    },
};

/// A test an event either passes or fails, written as an atom, or as an
/// operator applied to predicates: `!level`, `level >= 3 & message >> x`.
#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
pub enum Predicate {
    /// Something to compare rather than a comparison: what an event is tested
    /// against, and what a test is made of.
    Atom(Atom),
    /// `!p`
    Not(Box<Predicate>),
    /// `p op q`, where `op` is one of the symbols an operator can be: never
    /// `@`, `=>`, `!` or an unknown run, which join nothing. [`parse_operator`]
    /// is where that is checked, so a `Binary` built any other way has to
    /// check it too.
    Binary(Box<Predicate>, Symbol, Box<Predicate>),
    /// `out(COL, n)`, true of the events which are outliers in a column.
    Out(Out),
}

/// `out(COL, n)`: the events whose value in `column` is unusual among every
/// event's. Which those are depends on every event in the model, so they are
/// worked out when the filter is read against one; see
/// [`outliers`](crate::data::filter::outliers).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Out {
    pub column: Column,
    /// The standard deviations from the mean for a column of numbers, or the
    /// percentage of events the common values cover for one of text; `None`
    /// for the default.
    pub n: Option<f64>,
}

impl Hash for Out {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.column.hash(state);
        self.n.map(f64::to_bits).hash(state);
    }
}

impl fmt::Display for Out {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.n {
            Some(n) => write!(f, "out({}, {n})", self.column),
            None => write!(f, "out({})", self.column),
        }
    }
}

/// The leaf of a predicate.
#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
pub enum Atom {
    /// A column, standing for the value that column takes in the event.
    Column(Column),
    Number(Number),
    String(String),
    /// Only ever the right side of `<<` or the left of `>>`; see
    /// [`check_compared`].
    Range(Range),
}

/// `n..m`, the values from `n` up to but not including `m`, or `n..=m`, which
/// includes `m` too.
///
/// Its own atom rather than an operator joining two, so that a range is one
/// value to compare with and `<<` is a comparison like the others. Its ends
/// are a number or a string each, never a column or another range, and are
/// read as whatever they are compared with, the way the other side of `==`
/// is: `level << info..warn` is a range of levels.
#[derive(Clone, Debug, PartialEq, Hash, Serialize, Deserialize)]
pub struct Range {
    pub start: Box<Atom>,
    pub end: Box<Atom>,
    pub inclusive: bool,
}

/// Written as it is typed, with no space around the dots: a range reads as
/// one value, rather than as two joined by an operator.
impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.start.write(f)?;
        f.write_str(if self.inclusive { "..=" } else { ".." })?;
        self.end.write(f)
    }
}

impl Atom {
    /// An atom of digits and dots is a number, an atom which names a column is
    /// that column, and every other atom is a string -- so a column name typed
    /// wrong is a string to compare against rather than an error, which is the
    /// price of not having to quote the strings which need no quoting. Quoting
    /// is how to say that a string is what was meant: a quoted atom is a
    /// string whatever it holds.
    fn parse(name: &str, quoted: bool) -> Atom {
        if quoted {
            return Atom::String(name.to_owned());
        }

        // Shaped like a number and read as one: `1.2.3` is shaped like one and
        // is no number, so it is a string, as a version or a dotted name
        // should be.
        let digits = name.strip_prefix(['-', '+']).unwrap_or(name);
        if !digits.is_empty()
            && digits.chars().all(|c| c.is_numeric() || c == '.')
            && let Ok(number) = name.parse()
        {
            return Atom::Number(number);
        }

        match name.parse::<Column>() {
            Ok(column) => Atom::Column(column),
            Err(_) => Atom::String(name.to_owned()),
        }
    }
}

impl Atom {
    /// Write the atom the way it was typed, which is how a predicate is
    /// written back out -- as against the `Display` impl below, which
    /// describes it for an error message rather than spelling it.
    fn write(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Atom::Column(column) => write!(f, "{column}"),
            // `3.0` prints as `3`, which reads back as the same number: what
            // matters is the value, not the way it was spelled.
            Atom::Number(number) => write!(f, "{number}"),
            Atom::String(string) => write_string(string, f),
            Atom::Range(range) => write!(f, "{range}"),
        }
    }
}

/// Write a string in quotes, which is where the quotes a predicate is read
/// with go back.
///
/// Always quoted, even for text which would read back bare: the quotes are
/// what says that an atom is text rather than a column or a number, which is
/// the one thing a filter cannot be read without knowing.
///
/// Double quotes for preference here, where a filter is being written out, and
/// single ones where a whole line is; either way what comes back is a line
/// which could be typed again, escapes and all.
fn write_string(string: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&quote(string, '"'))
}

/// Written for the errors which name an operand, so that they can say what
/// kind of thing it was as well as what it said.
impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Atom::Column(column) => write!(f, "the column `{column}`"),
            Atom::Number(number) => write!(f, "the number `{number}`"),
            // Shown rather than pasted in, so a string holding a newline is
            // one line of message; see `args::shown`.
            Atom::String(string) => write!(f, "the string `{}`", args::shown(string)),
            Atom::Range(range) => write!(f, "the range `{range}`"),
        }
    }
}

/// Written back out as a line which could have been typed, for the status bar,
/// which says what the table is being filtered by.
///
/// Every compound operand is parenthesised, so the shape of a predicate can be
/// read off it without knowing what binds tighter than what -- only the
/// outermost predicate goes without, having nothing around it to be read as
/// part of. What comes out of [`Predicate::parse`] round trips through here.
impl fmt::Display for Predicate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Predicate::Atom(atom) => atom.write(f),
            Predicate::Out(out) => write!(f, "{out}"),
            Predicate::Not(predicate) => {
                f.write_str("!")?;
                predicate.write_operand(f)
            }
            Predicate::Binary(lhs, op, rhs) => {
                lhs.write_operand(f)?;
                write!(f, " {op} ")?;
                rhs.write_operand(f)
            }
        }
    }
}

/// Building predicates out of others, for the commands which write a filter
/// rather than read one.
impl Predicate {
    /// `lhs op rhs`, unchecked: whoever builds one makes sure `op` is one which
    /// joins the two; see [`Predicate::Binary`].
    pub fn binary(lhs: Predicate, op: Symbol, rhs: Predicate) -> Predicate {
        Predicate::Binary(Box::new(lhs), op, Box::new(rhs))
    }

    pub fn and(lhs: Predicate, rhs: Predicate) -> Predicate {
        Predicate::binary(lhs, Symbol::And, rhs)
    }

    pub fn or(lhs: Predicate, rhs: Predicate) -> Predicate {
        Predicate::binary(lhs, Symbol::Or, rhs)
    }

    /// A column on its own, which asks whether an event has anything in it.
    pub fn column(column: Column) -> Predicate {
        Predicate::Atom(Atom::Column(column))
    }

    /// The two ANDed together, or whichever of them there is.
    pub fn both(lhs: Option<Predicate>, rhs: Option<Predicate>) -> Option<Predicate> {
        match (lhs, rhs) {
            (Some(lhs), Some(rhs)) => Some(Predicate::and(lhs, rhs)),
            (one, None) | (None, one) => one,
        }
    }

    /// The parts of the top-level conjunction: `a & (b & c)` is `a`, `b` and
    /// `c`.
    pub fn conjuncts(&self) -> Vec<&Predicate> {
        match self {
            Predicate::Binary(lhs, Symbol::And, rhs) => {
                let mut parts = lhs.conjuncts();
                parts.extend(rhs.conjuncts());
                parts
            }
            predicate => vec![predicate],
        }
    }

    /// Every `out(..)` in the predicate, left to right.
    pub fn outs(&self) -> Vec<&Out> {
        match self {
            Predicate::Out(out) => vec![out],
            Predicate::Atom(_) => Vec::new(),
            Predicate::Not(p) => p.outs(),
            Predicate::Binary(lhs, _, rhs) => {
                let mut outs = lhs.outs();
                outs.extend(rhs.outs());
                outs
            }
        }
    }

    /// Each part of the top-level conjunction put through `f`, left to right,
    /// and ANDed back together the way it was written; a part `f` gives
    /// nothing back for is left out, and `None` is a conjunction with nothing
    /// left in it.
    fn map_conjuncts(
        self,
        f: &mut impl FnMut(Predicate) -> Option<Predicate>,
    ) -> Option<Predicate> {
        match self {
            Predicate::Binary(lhs, Symbol::And, rhs) => {
                // Left before right, which is what makes "the first" of
                // something in a conjunction the leftmost.
                let lhs = lhs.map_conjuncts(f);
                Predicate::both(lhs, rhs.map_conjuncts(f))
            }
            predicate => f(predicate),
        }
    }
}

impl Predicate {
    /// Read a predicate from a command's arguments.
    ///
    /// `!` binds tightest, then the comparisons, then `&` and `|`, so
    /// `!a & b == c` reads as `(!a) & (b == c)` with no parentheses in it.
    /// Parentheses are for the ties precedence leaves: `&` and `|` bind
    /// equally tightly, so which of them comes first has to be written down.
    ///
    /// `group(id)` is read against `model` into the fields of that group, and
    /// stands for any of them: `x == group(a)` is `x == f | x == g` for its
    /// fields `f` and `g`, and `group(a)` alone is `f | g`.
    pub fn parse(args: &[ParsedArg], model: &Model) -> Result<Predicate, UserError> {
        Ok(Predicate::parse_operand(args, model)?.into_predicate())
    }

    /// [`Predicate::parse`], stopping short of expanding a group which is the
    /// whole of what was read: `(group(a))` is still a group to compare with.
    fn parse_operand(args: &[ParsedArg], model: &Model) -> Result<Operand, UserError> {
        let (predicate, rest) = Predicate::connective(args, model)?;
        match rest {
            [] => Ok(predicate),
            // The predicate ended and the arguments did not, so whatever
            // comes next was there to join what is on either side of it.
            [arg, ..] => Err(match parse_operator(arg) {
                Err(e) => e,
                // The two lookaheads below take every operator there is, so
                // one which is left over here is not an operator.
                Ok(_) => unreachable!(),
            }),
        }
    }

    /// `p`, `p & p & p`, `p | p | p`: the loosest binding, and the only level
    /// which chains -- and only in one operator, since `&` and `|` bind
    /// equally tightly and mixing them says nothing about which comes first.
    fn connective<'a>(
        args: &'a [ParsedArg],
        model: &Model,
    ) -> Result<(Operand, &'a [ParsedArg]), UserError> {
        let (mut lhs, mut rest) = Predicate::comparison(args, model)?;
        let mut chained: Option<Symbol> = None;

        while let Some((op, tail)) = Predicate::operator(rest, false) {
            if let Some(first) = &chained
                && *first != op
            {
                // The second operator: the first one was read without
                // complaint, and it is the change of operator which the
                // parentheses have to settle. `rest` still starts at the
                // operator here -- it is stepped past at the end of the loop.
                return Err(rest[0].error(format!(
                    "`{first}` and `{op}` bind equally tightly, so which of them comes first has to be written with parentheses"
                )));
            }

            let (rhs, tail) = Predicate::comparison(tail, model)?;
            let (lhs_p, rhs_p) = (lhs.into_predicate(), rhs.into_predicate());
            check_operand(&op, "left", &lhs_p)?;
            check_operand(&op, "right", &rhs_p)?;
            lhs = Operand::Predicate(Predicate::binary(lhs_p, op.clone(), rhs_p));
            chained = Some(op);
            rest = tail;
        }

        Ok((lhs, rest))
    }

    /// `p`, `p == p`: a comparison takes a column on either side, so a chain
    /// of them can only be a mistake -- it is read left to right and rejected
    /// by that rule, which says more than refusing to read it would.
    ///
    /// A group on either side makes a comparison for each of its fields, any
    /// of which may be true: with a group on both sides, one for each pair.
    fn comparison<'a>(
        args: &'a [ParsedArg],
        model: &Model,
    ) -> Result<(Operand, &'a [ParsedArg]), UserError> {
        let (mut lhs, mut rest) = Predicate::range(args, model)?;

        while let Some((op, tail)) = Predicate::operator(rest, true) {
            let typed = tail;
            let (rhs, tail) = Predicate::range(tail, model)?;
            lhs.check(&op, "left")?;
            rhs.check(&op, "right")?;
            let rhs = rhs.operands();
            let mut compared = Vec::new();
            for l in lhs.operands() {
                for r in &rhs {
                    // Either literal is the first thing on its own side.
                    check_literal(&op, &l, r, &typed[0])?;
                    check_literal(&op, r, &l, &args[0])?;
                    compared.push(Predicate::binary(l.clone(), op.clone(), r.clone()));
                }
            }
            lhs = Operand::Predicate(any(compared));
            rest = tail;
        }

        Ok((lhs, rest))
    }

    /// `p`, `n..m`, `n..=m`: tighter than a comparison, so `line << 1..5`
    /// compares the line with a range. Read left to right as a comparison is,
    /// and for the same reason: `1..5..9` is then refused for having a range
    /// where an end belongs, which says what is wrong with it.
    fn range<'a>(
        args: &'a [ParsedArg],
        model: &Model,
    ) -> Result<(Operand, &'a [ParsedArg]), UserError> {
        let (mut lhs, mut rest) = Predicate::unary(args, model)?;

        while let [op, tail @ ..] = rest
            && let Some(text) = op.unquoted()
            && is_range(text)
        {
            let (rhs, tail) = Predicate::unary(tail, model)?;
            // Literals only: a column at an end would make the range a
            // different one for every event, and no longer a value.
            let end = |side, operand: &Operand| {
                match operand {
                Operand::Predicate(Predicate::Atom(atom @ (Atom::Number(_) | Atom::String(_)))) => {
                    Ok(Box::new(atom.clone()))
                }
                Operand::Predicate(Predicate::Atom(atom)) => Err(op.error(format!(
                    "`{text}` makes a range out of two numbers or strings, and its {side} side is {atom}"
                ))),
                Operand::Group(id, _) => Err(op.error(format!(
                    "`{text}` makes a range out of two numbers or strings, and its {side} side is the group `{}`",
                    args::shown(id)
                ))),
                _ => Err(op.error(format!(
                    "`{text}` makes a range out of two numbers or strings, and its {side} side is a predicate"
                ))),
            }
            };
            lhs = Operand::Predicate(Predicate::Atom(Atom::Range(Range {
                start: end("left", &lhs)?,
                end: end("right", &rhs)?,
                inclusive: text == "..=",
            })));
            rest = tail;
        }

        Ok((lhs, rest))
    }

    /// `!p`, or an operand on its own. The tightest binding there is, so `!`
    /// takes the one operand after it: negating a comparison needs the
    /// parentheses of `!(a == b)`.
    fn unary<'a>(
        args: &'a [ParsedArg],
        model: &Model,
    ) -> Result<(Operand, &'a [ParsedArg]), UserError> {
        match args {
            [op, rest @ ..] if op.unquoted().map(str::parse) == Some(Ok(Symbol::Not)) => {
                let (operand, rest) = Predicate::unary(rest, model)?;
                let not = Predicate::Not(Box::new(operand.into_predicate()));
                Ok((Operand::Predicate(not), rest))
            }
            [arg, rest @ ..] => Ok((Predicate::operand(arg, model)?, rest)),
            [] => Err(UserError::Other(
                "expected a predicate, found the end of the arguments".to_owned(),
            )),
        }
    }

    /// A column, or a parenthesised predicate -- which is where precedence
    /// starts again from the loosest binding.
    fn operand(arg: &ParsedArg, model: &Model) -> Result<Operand, UserError> {
        match &arg.kind {
            ParsedArgKind::Atom(args::Atom {
                text: name, quoted, ..
            }) => {
                // An operator lands here when it is used where a predicate
                // was expected, and `no column named `>=`` would say the
                // wrong thing about it. Quoted, the same characters are a
                // string like any other.
                if !quoted && ((!name.is_empty() && name.chars().all(is_symbol)) || is_range(name))
                {
                    return Err(arg.error(format!("expected a predicate, found operator `{name}`")));
                }
                Ok(Operand::Predicate(Predicate::Atom(Atom::parse(
                    name, *quoted,
                ))))
            }
            ParsedArgKind::Group(args) => Predicate::parse_operand(args, model),
            ParsedArgKind::Call(name, args) if name.text == "out" => {
                Predicate::out(arg, args, model).map(Operand::Predicate)
            }
            // Any other call names a column or a group of them:
            // `field(count)` and `group(foo)` are written that way, so a call
            // which is neither is an error rather than a string the way an
            // unknown word is -- nobody types parentheses by mistake.
            ParsedArgKind::Call(..) => {
                let (name, ..) = column_text(arg).expect("a call names a column");
                match read_columns(&name, model) {
                    Ok(Named::Column(column)) => Ok(Operand::Predicate(Predicate::column(column))),
                    Ok(Named::Group(id, columns)) => Ok(Operand::Group(id, columns)),
                    Err(message) => Err(arg.error(message)),
                }
            }
            // A module path, as `target == app::db` compares the target with:
            // the string it would be quoted.
            ParsedArgKind::Path(p) => {
                Ok(Operand::Predicate(Predicate::Atom(Atom::String(p.text()))))
            }
            ParsedArgKind::Pair(..) => Err(arg.error(format!("expected a predicate, found {arg}"))),
        }
    }

    /// `out(COL)` or `out(COL, n)`, `arg` being the whole call and `args`
    /// what is inside its parentheses.
    fn out(arg: &ParsedArg, args: &[ParsedArg], model: &Model) -> Result<Predicate, UserError> {
        let (column, n) = match args {
            [column] => (column, None),
            [column, n] => (column, Some(n)),
            _ => {
                return Err(
                    arg.error("`out` takes a column, and optionally a number after it".to_owned())
                );
            }
        };
        let column = match column_text(column).map(|(name, ..)| read_columns(&name, model)) {
            Some(Ok(Named::Column(column))) => column,
            Some(Ok(Named::Group(id, _))) => {
                return Err(column.error(format!(
                    "`out` takes a column, and not the group `{}`",
                    args::shown(&id)
                )));
            }
            Some(Err(message)) => return Err(column.error(message)),
            None => return Err(column.error(format!("`out` takes a column, found {column}"))),
        };
        let n = match n {
            None => None,
            Some(n) => match n.unquoted().map(str::parse) {
                Some(Ok(number)) => Some(number),
                _ => {
                    return Err(
                        n.error(format!("`out` takes a number after its column, found {n}"))
                    );
                }
            },
        };
        Ok(Predicate::Out(Out { column, n }))
    }

    /// `self op rhs`, for joining two predicates which were read separately --
    /// as `filter &=` joins the one it reads to the filter already set.
    ///
    /// `op` is `&` or `|`, and each side is checked as the parser would have
    /// checked it, so what comes out is a predicate which could have been
    /// typed: `filter foo` then `filter &= level` is refused, as
    /// `filter foo & level` is.
    pub fn join(self, op: Symbol, rhs: Predicate) -> Result<Predicate, UserError> {
        debug_assert!(!compares(&op), "`{op}` is no connective");
        check_operand(&op, "left", &self)?;
        check_operand(&op, "right", &rhs)?;
        Ok(Predicate::binary(self, op, rhs))
    }

    /// The operator at the front of `args`, if there is one and it binds at
    /// the level asked for. An argument which is no operator at all is left
    /// where it is, for the caller which knows what it was expecting.
    fn operator(args: &[ParsedArg], comparing: bool) -> Option<(Symbol, &[ParsedArg])> {
        let [arg, rest @ ..] = args else {
            return None;
        };
        let op = parse_operator(arg).ok()?;
        (compares(&op) == comparing).then_some((op, rest))
    }

    /// Write the predicate as the operand of another, in parentheses unless it
    /// is an atom.
    ///
    /// More parentheses than the parser asks for: `!level` and a comparison
    /// inside a `&` would both read the same way without them. They are
    /// written anyway, so that reading a filter back needs nothing known about
    /// precedence.
    fn write_operand(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Predicate::Atom(atom) => return atom.write(f),
            Predicate::Out(out) => return write!(f, "{out}"),
            _ => {}
        }

        f.write_str("(")?;
        fmt::Display::fmt(self, f)?;
        f.write_str(")")
    }
}

/// What a level of the parse reads before it is known what it is part of: a
/// predicate, or `group(id)`, which a comparison makes one comparison of for
/// each field and anything else reads as having any of them.
///
/// Never part of a [`Predicate`]: a group is read into its fields as the line
/// is, so a filter says the same thing whatever events are read after it.
enum Operand {
    Predicate(Predicate),
    /// The id as it was typed, for the errors which name it, and the fields
    /// of the group, in alphabetical order and never none.
    Group(String, Vec<Column>),
}

impl Operand {
    /// The operand as a predicate of its own: a group is true of an event
    /// which has any of its fields.
    fn into_predicate(self) -> Predicate {
        match self {
            Operand::Predicate(predicate) => predicate,
            Operand::Group(..) => any(self.operands()),
        }
    }

    /// What the operand stands for on one side of a comparison: itself, or
    /// each of a group's fields.
    fn operands(self) -> Vec<Predicate> {
        match self {
            Operand::Predicate(predicate) => vec![predicate],
            Operand::Group(_, columns) => columns.into_iter().map(Predicate::column).collect(),
        }
    }

    /// [`check_operand`], for the operand of a comparison. A group is its
    /// fields, which are columns, so it is compared the way a column is.
    fn check(&self, symbol: &Symbol, side: &str) -> Result<(), UserError> {
        match self {
            Operand::Predicate(predicate) => check_operand(symbol, side, predicate),
            Operand::Group(..) => Ok(()),
        }
    }
}

/// The predicates joined by `|`, in order, left to right: any of them.
fn any(predicates: impl IntoIterator<Item = Predicate>) -> Predicate {
    predicates
        .into_iter()
        .reduce(Predicate::or)
        .expect("there is something to join")
}

/// The operator one argument reads as, if it is one an operator can be
/// written with.
fn parse_operator(arg: &ParsedArg) -> Result<Symbol, UserError> {
    // A quoted atom is a string, so `'&'` joins nothing -- it is a value to
    // compare against, in an operator's place.
    let Some(op) = arg.unquoted() else {
        return Err(arg.error(format!("expected an operator, found {arg}")));
    };
    let Ok(symbol) = op.parse::<Symbol>();
    match symbol {
        Symbol::EqEq
        | Symbol::NotEq
        | Symbol::Gt
        | Symbol::Lt
        | Symbol::Gte
        | Symbol::Lte
        | Symbol::Contains
        | Symbol::StartsWith
        | Symbol::EndsWith
        | Symbol::Within
        | Symbol::And
        | Symbol::Or => Ok(symbol),
        Symbol::Not => {
            Err(arg.error(format!("`{op}` joins no two predicates")))
        }
        // Reaching here, one is anywhere but at the front of a `filter` line,
        // which is the only place it means anything.
        Symbol::AndEq | Symbol::OrEq => Err(arg.error(format!(
            "`{op}` adds to the filter already set, so it can only come first in `filter`'s arguments"
        ))),
        // A run of symbols was written to be an operator, whether or not it
        // spells one; a word was not.
        Symbol::Unknown(_) if !op.is_empty() && op.chars().all(is_symbol) => {
            Err(arg.error(format!("`{op}` joins no two predicates")))
        }
        Symbol::Unknown(_) => Err(arg.error(format!("expected an operator, found `{op}`"))),
    }
}

/// Whether the operator compares two values, or joins two predicates. Which it
/// is decides both how tightly it binds and what it takes on either side.
fn compares(symbol: &Symbol) -> bool {
    !matches!(symbol, Symbol::And | Symbol::Or)
}

/// A comparison compares two values and a connective joins two predicates;
/// neither reads the other's operands. `(a == b) == c` would compare two
/// answers, and `3 & level` would join a number to a predicate.
///
/// A column is the one atom which is both: it is a value to compare, and on
/// its own it is the predicate "the event has one", so `span & level >= warn`
/// asks what it looks like it asks. A number or a string is true of every
/// event, so joining one to a predicate says nothing -- which is nearly always
/// a column name typed wrong, since that is what an unknown word becomes.
fn check_operand(symbol: &Symbol, side: &str, operand: &Predicate) -> Result<(), UserError> {
    match (compares(symbol), operand) {
        (true, Predicate::Atom(atom)) => check_compared(symbol, side, atom),
        (
            false,
            Predicate::Not(_)
            | Predicate::Binary(..)
            | Predicate::Out(_)
            | Predicate::Atom(Atom::Column(_)),
        ) => Ok(()),
        (true, _) => Err(UserError::Other(format!(
            "`{symbol}` compares two columns, and its {side} side is a predicate"
        ))),
        (false, Predicate::Atom(atom)) => Err(UserError::Other(format!(
            "`{symbol}` joins two predicates, and its {side} side is {atom}, which is true of every event"
        ))),
    }
}

/// Any value can be compared with any other, except that a range can only be
/// what `<<` or `>>` looks for the other side in.
///
/// Checked here rather than left to fail event by event, as `level > 3` is:
/// `level == 1..5` is false of every event there could ever be, where
/// `level > 3` is only false of the ones there are.
fn check_compared(symbol: &Symbol, side: &str, atom: &Atom) -> Result<(), UserError> {
    match (symbol, side, atom) {
        (Symbol::Within, "right", _) | (Symbol::Contains, "left", _) => Ok(()),
        (_, _, Atom::Range(_)) => Err(UserError::Other(format!(
            "`{symbol}` compares two values, and its {side} side is {atom}, which only the right side of `<<` or the left side of `>>` can be"
        ))),
        _ => Ok(()),
    }
}

/// Text compared with a level or a time is read as one, and text which does not
/// read as one compares with nothing: the filter would be false of every event,
/// which looks like a log with nothing in it. `typed` is the argument the
/// literal was typed as.
///
/// The operators which read the text on the screen, like `time >> '07:04'`, take
/// any text.
fn check_literal(
    op: &Symbol,
    column: &Predicate,
    literal: &Predicate,
    typed: &ParsedArg,
) -> Result<(), UserError> {
    let (Predicate::Atom(Atom::Column(column)), Predicate::Atom(literal)) = (column, literal)
    else {
        return Ok(());
    };
    let literals: &[&Atom] = match (op, literal) {
        (_, Atom::Range(range)) => &[&range.start, &range.end],
        (Symbol::Contains | Symbol::Within | Symbol::StartsWith | Symbol::EndsWith, _) => &[],
        _ => &[literal],
    };
    for literal in literals {
        let Atom::String(text) = literal else {
            continue;
        };
        match column {
            Column::Level if text.parse::<Level>().is_err() => {
                return Err(typed
                    .error(format!("`{}` is not a level", args::shown(text)))
                    .suggesting(
                        "expected one of",
                        ["trace", "debug", "info", "warn", "error"]
                            .map(str::to_owned)
                            .to_vec(),
                    ));
            }
            Column::Date | Column::Time if parse_timestamp(text).is_none() => {
                return Err(typed.error(format!(
                    "`{}` is not a whole timestamp, such as '2026-08-24T07:04:38Z'; use `>>` to look for part of a {column}",
                    args::shown(text)
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

/// The spans view's window: the span whose children are the top of its tree,
/// kept in the filter as `span >>> "path"` so that the events are held to the
/// same part of the trace the tree is.
impl Predicate {
    /// The path of the window, if the filter has one: a `span >>> "path"` in
    /// its top-level conjunction, the first where there are more. Anywhere
    /// else -- ORed with something, or under a `!` -- it does not hold every
    /// event to the span, so it is no window.
    pub fn span_window(&self) -> Option<String> {
        self.conjuncts()
            .into_iter()
            .find_map(window_path)
            .map(span_path)
    }

    /// `filter` with its window moved to `path`, or taken out for `None`.
    ///
    /// Put where the first window was, and every other one taken out, so
    /// that there is one to read back; ANDed onto the end where there was
    /// none. The rest of the filter is left as it was written.
    pub fn with_span_window(filter: Option<Predicate>, path: Option<&str>) -> Option<Predicate> {
        let mut window = path.map(|path| {
            Predicate::binary(
                Predicate::column(Column::Span),
                Symbol::StartsWith,
                Predicate::Atom(Atom::String(path.to_owned())),
            )
        });
        let filter = filter.and_then(|filter| {
            filter.map_conjuncts(&mut |p| match window_path(&p) {
                Some(_) => window.take(),
                None => Some(p),
            })
        });
        Predicate::both(filter, window)
    }
}

/// The literal of `span >>> "path"`.
fn window_path(predicate: &Predicate) -> Option<&str> {
    match predicate {
        Predicate::Binary(lhs, Symbol::StartsWith, rhs) => match (&**lhs, &**rhs) {
            (Predicate::Atom(Atom::Column(Column::Span)), Predicate::Atom(Atom::String(path))) => {
                Some(path)
            }
            _ => None,
        },
        _ => None,
    }
}

/// Picking values into a filter and out of it again, for the side bars which
/// list the values of something -- `navigate`'s columns, `fields`' fields --
/// and toggle the one picked.
///
/// What a value is, and which predicate asks for it, is the side bar's to say:
/// `read` is the value a predicate asks for, if it asks for one. The values
/// the filter holds are those in a disjunction of them in its top-level
/// conjunction, since that is the only place a value is sure to narrow the
/// table to itself -- `level == warn | target == a` shows the events of every
/// target, and `!(target == a)` the events of all but one.
pub(crate) type ReadValue<'a> = &'a dyn Fn(&Predicate) -> Option<String>;

impl Predicate {
    /// The values the filter holds the events to; see [`ReadValue`].
    pub(crate) fn values(&self, read: ReadValue) -> Vec<String> {
        self.conjuncts()
            .into_iter()
            .filter_map(|p| disjunction_of(p, read))
            .flatten()
            .map(|(_, value)| value)
            .collect()
    }

    /// The filter with `values` -- each beside the predicate which asks for
    /// it -- put into it, or taken out of it if every one of them is there
    /// already.
    ///
    /// Taken out of every disjunction of values in the top-level conjunction,
    /// and a disjunction left with nothing in it goes altogether. Those which
    /// are not there already are ORed onto the first of them, one at a time,
    /// or where there is none, ANDed onto the end of the filter as a
    /// disjunction of their own -- after the values `displaced` picks out are
    /// taken out, which the ones put in would make no sense beside.
    ///
    /// Everything else in the filter is left as it was written.
    pub(crate) fn toggle(
        filter: Option<Predicate>,
        read: ReadValue,
        values: &[(String, Predicate)],
        displaced: &dyn Fn(&str) -> bool,
    ) -> Option<Predicate> {
        let held = filter.as_ref().map(|f| f.values(read)).unwrap_or_default();
        let missing: Vec<&Predicate> = values
            .iter()
            .filter(|(value, _)| !held.contains(value))
            .map(|(_, predicate)| predicate)
            .collect();
        if missing.is_empty() {
            return remove(filter?, read, &|t| values.iter().any(|(v, _)| v == t));
        }

        let new = missing.iter().copied().cloned().reduce(Predicate::or);
        let Some(filter) = filter.and_then(|f| remove(f, read, displaced)) else {
            return new;
        };
        let mut added = false;
        let filter = filter.map_conjuncts(&mut |p| {
            if added || disjunction_of(&p, read).is_none() {
                return Some(p);
            }
            added = true;
            Some(missing.iter().copied().cloned().fold(p, Predicate::or))
        });
        match added {
            true => filter,
            false => Predicate::both(filter, new),
        }
    }
}

/// The values a predicate ORs together, if that is all it does --
/// `target == a | target >>> b`, or a single `target == a` -- each beside the
/// part of it which asks for it.
fn disjunction_of<'a>(
    predicate: &'a Predicate,
    read: ReadValue,
) -> Option<Vec<(&'a Predicate, String)>> {
    match predicate {
        Predicate::Binary(lhs, Symbol::Or, rhs) => {
            let mut values = disjunction_of(lhs, read)?;
            values.extend(disjunction_of(rhs, read)?);
            Some(values)
        }
        _ => Some(vec![(predicate, read(predicate)?)]),
    }
}

/// The values `taken` picks out of each disjunction of values in the
/// conjunction; `None` where nothing is left.
///
/// What is kept is kept as it was written, and ORed left to right as the
/// parser reads a chain of them.
fn remove(
    predicate: Predicate,
    read: ReadValue,
    taken: &dyn Fn(&str) -> bool,
) -> Option<Predicate> {
    predicate.map_conjuncts(&mut |p| match disjunction_of(&p, read) {
        Some(values) if values.iter().any(|(_, v)| taken(v)) => values
            .into_iter()
            .filter(|(_, v)| !taken(v))
            .map(|(p, _)| p.clone())
            .reduce(Predicate::or),
        _ => Some(p),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;

    /// The arguments of a line, for the lines which are meant to parse at all.
    fn args(input: &str) -> Vec<ParsedArg> {
        parse_args(input).unwrap_or_else(|e| panic!("`{input}` did not parse: {e}"))
    }

    /// The predicate a whole line reads as, for the lines which read as one.
    fn predicate(input: &str) -> Predicate {
        Predicate::parse(&args(input), &Model::new())
            .unwrap_or_else(|e| panic!("`{input}` is no predicate: {e}"))
    }

    /// Why a line is no predicate.
    ///
    /// The message alone: which word is reported is what these tests are
    /// about, and where in the line it was is
    /// `a_predicate_error_points_at_the_word_it_is_about`.
    fn not_a_predicate(input: &str) -> String {
        match Predicate::parse(&args(input), &Model::new()) {
            Ok(p) => panic!("`{input}` reads as a predicate: {p:?}"),
            Err(e) => e.message().to_owned(),
        }
    }

    /// The span a line's error points at, for the errors which point at one.
    fn error_span(input: &str) -> Option<(usize, usize)> {
        match Predicate::parse(&args(input), &Model::new()) {
            Ok(p) => panic!("`{input}` reads as a predicate: {p:?}"),
            Err(UserError::InputError(e) | UserError::UnclosedParen(e, _)) => Some(e.span()),
            Err(UserError::Other(_)) => None,
        }
    }

    #[test]
    fn a_module_path_is_the_string_it_would_be_quoted() {
        assert_eq!(
            predicate("target >>> app::db"),
            predicate(r#"target >>> "app::db""#)
        );
    }

    #[test]
    fn text_compared_with_a_level_or_a_time_has_to_be_one() {
        assert_eq!(
            not_a_predicate("level >= warning"),
            "`warning` is not a level"
        );
        assert_eq!(error_span("level >= warning"), Some((9, 7)));
        // On either side, at either end of a range, and under a `!`.
        assert_eq!(error_span("warning < level"), Some((0, 7)));
        for line in [
            "level << info..fatal",
            "level & !(level == fatal)",
            "time > '00:00'",
            "date == '2026-08-24'",
            "time << '07:00'..'08:00'",
        ] {
            not_a_predicate(line);
        }
        // Text is all the rest of these look for, and a number was not typed
        // to be a level.
        for line in [
            "level >= WARN",
            "level >> war",
            "level >>> w",
            "time >> '07:04'",
            "'07:04' << time",
            "time >= '2026-08-24T07:04:38Z'",
            "level > 3",
            "message == warning",
        ] {
            predicate(line);
        }
    }

    #[test]
    fn a_predicate_error_points_at_the_word_it_is_about() {
        // The operator, not the operand beside it: the word the message names
        // is the word the caret has to sit under.
        assert_eq!(error_span("level @ time"), Some((6, 1)));
        assert_eq!(error_span("level && time"), Some((6, 2)));
        assert_eq!(error_span("level == time == span"), None);
        // The second operator of a mixed chain, since the first one was read
        // without complaint.
        assert_eq!(error_span("level & time | span"), Some((13, 1)));
        // A predicate in an operator's place, and an operator in a
        // predicate's.
        assert_eq!(error_span("level 'and' time"), Some((7, 3)));
        assert_eq!(error_span("(>= level)"), Some((1, 2)));
        // Inside a group, the positions still count from the start of the
        // whole line -- a group is not a line of its own.
        assert_eq!(error_span("a & (b @ c)"), Some((7, 1)));
        // Nothing was typed to point at.
        assert_eq!(error_span(""), None);
    }

    fn column(column: Column) -> Predicate {
        Predicate::Atom(Atom::Column(column))
    }

    fn number(number: f64) -> Predicate {
        Predicate::Atom(Atom::Number(number.into()))
    }

    fn string(string: &str) -> Predicate {
        Predicate::Atom(Atom::String(string.to_owned()))
    }

    fn binary(lhs: Predicate, op: Symbol, rhs: Predicate) -> Predicate {
        Predicate::Binary(Box::new(lhs), op, Box::new(rhs))
    }

    fn range(start: Predicate, end: Predicate, inclusive: bool) -> Predicate {
        let end_atom = |p| match p {
            Predicate::Atom(atom) => Box::new(atom),
            p => panic!("no end of a range: {p:?}"),
        };
        Predicate::Atom(Atom::Range(Range {
            start: end_atom(start),
            end: end_atom(end),
            inclusive,
        }))
    }

    #[test]
    fn a_range_is_two_values_and_the_dots_between_them() {
        assert_eq!(predicate("1 .. 5"), range(number(1.0), number(5.0), false));
        assert_eq!(predicate("1..5"), range(number(1.0), number(5.0), false));
        assert_eq!(predicate("1 ..= 5"), range(number(1.0), number(5.0), true));
        assert_eq!(
            predicate("-1.5..=2"),
            range(number(-1.5), number(2.0), true)
        );
        // Two dots end the number they touch, so `1..2` is no longer the
        // string it was shaped like before there were ranges.
        assert_eq!(predicate("1..2"), range(number(1.0), number(2.0), false));
        // Strings, bare or quoted, which are read as whatever they are
        // compared with once they are compared -- a level, here.
        assert_eq!(
            predicate("info..warn"),
            range(string("info"), string("warn"), false)
        );
        assert_eq!(
            predicate("'2026-08-24T07:00Z'..='2026-08-24T08:00Z'"),
            range(
                string("2026-08-24T07:00Z"),
                string("2026-08-24T08:00Z"),
                true
            )
        );
    }

    #[test]
    fn a_range_binds_tighter_than_a_comparison() {
        // So `<<` needs no parentheses around what it compares with.
        assert_eq!(
            predicate("line << 1 .. 5"),
            binary(
                column(Column::Line),
                Symbol::Within,
                range(number(1.0), number(5.0), false)
            )
        );
        assert_eq!(predicate("line<<1..=5"), predicate("line << (1 ..= 5)"));
        assert_eq!(predicate("1..=5>>line"), predicate("(1 ..= 5) >> line"));
    }

    #[test]
    fn a_range_is_made_of_two_literals_and_nothing_else() {
        // A column at an end would make it a different range for every
        // event, and a range no value to compare with.
        assert_eq!(
            not_a_predicate("level .. 5"),
            "`..` makes a range out of two numbers or strings, and its left side is the column `level`"
        );
        assert_eq!(
            not_a_predicate("1 .. (level == 3)"),
            "`..` makes a range out of two numbers or strings, and its right side is a predicate"
        );
        // A range is no end, so a chain of them is refused by the same rule
        // rather than read as something it cannot mean.
        assert_eq!(
            not_a_predicate("1 .. 5 .. 9"),
            "`..` makes a range out of two numbers or strings, and its left side is the range `1..5`"
        );
        assert_eq!(
            not_a_predicate("1 .."),
            "expected a predicate, found the end of the arguments"
        );
        // The dots where a predicate belongs are an operator out of place,
        // not a string.
        assert_eq!(
            not_a_predicate(".. 5"),
            "expected a predicate, found operator `..`"
        );
        // Pointed at the operator, which is what the message is about.
        assert_eq!(error_span("level .. 5"), Some((6, 2)));
    }

    #[test]
    fn within_and_contains_take_any_value_on_either_side() {
        // Any column, since the ends are read as whatever it holds, and a
        // literal as well, as `3 == 3` is allowed.
        for input in [
            "line << 1..5",
            "level << info..warn",
            "time << '2026-08-24T07:00Z'..'2026-08-24T08:00Z'",
            "message << a..n",
            "field(count) << 1..5",
            "3 << 1..5",
            "1..5 >> line",
            "line << 5",
            "message << 'a b'",
            "message << target",
        ] {
            predicate(input);
        }
    }

    #[test]
    fn only_the_containing_side_of_a_comparison_can_be_a_range() {
        for (input, op, side) in [
            ("(1..5) << (1..5)", "<<", "left"),
            ("(1..5) >> (1..5)", ">>", "right"),
            ("line == 1 .. 5", "==", "right"),
            ("1 .. 5 > line", ">", "left"),
        ] {
            assert_eq!(
                not_a_predicate(input),
                format!(
                    "`{op}` compares two values, and its {side} side is the range `1..5`, which only the right side of `<<` or the left side of `>>` can be"
                )
            );
        }
        // A range is a literal, and as true of every event as one.
        assert_eq!(
            not_a_predicate("line & 1 .. 5"),
            "`&` joins two predicates, and its right side is the range `1..5`, which is true of every event"
        );
    }

    #[test]
    fn a_column_is_a_predicate_on_its_own() {
        assert_eq!(predicate("level"), column(Column::Level));
    }

    #[test]
    fn a_word_which_is_no_column_is_a_string() {
        // Which is what makes `message >> timeout` writable without
        // quotes, and what a column name typed wrong costs: it is a string
        // the events are compared against rather than an error.
        assert_eq!(predicate("origin"), string("origin"));
        assert_eq!(predicate("levl"), string("levl"));
        // Quoting is what a string needs to hold whitespace, or nothing.
        assert_eq!(predicate("'a b'"), string("a b"));
        assert_eq!(predicate("''"), string(""));
    }

    #[test]
    fn an_atom_of_digits_and_dots_is_a_number() {
        assert_eq!(predicate("3"), number(3.0));
        assert_eq!(predicate("1.5"), number(1.5));
        assert_eq!(
            predicate("level == 3"),
            binary(column(Column::Level), Symbol::EqEq, number(3.0))
        );
    }

    #[test]
    fn an_atom_shaped_like_a_number_but_reading_as_none_is_a_string() {
        // A version or a dotted name is written out of the same characters a
        // number is, and needs no quoting to be one.
        assert_eq!(predicate("1.2.3"), string("1.2.3"));
        assert_eq!(predicate("'.'"), string("."));
        // `3.` is a number Rust reads, so it is one here: what counts is
        // whether the text reads as a number, not how it is spelled.
        assert_eq!(predicate("3."), number(3.0));
    }

    #[test]
    fn a_sign_in_front_of_a_number_is_part_of_it() {
        assert_eq!(predicate("-5"), number(-5.0));
        assert_eq!(predicate("+5"), number(5.0));
        assert_eq!(predicate("-1.5"), number(-1.5));
        assert_eq!(
            predicate("level > -1"),
            binary(column(Column::Level), Symbol::Gt, number(-1.0))
        );
        // A sign in front of anything else is part of a string, as `-` on its
        // own is.
        assert_eq!(predicate("-level"), string("-level"));
        assert_eq!(predicate("-"), string("-"));
    }

    #[test]
    fn a_quoted_atom_is_a_string_whatever_it_holds() {
        // Which is how to say that a column's name, a number or an operator is
        // the text to compare against rather than what it usually means.
        assert_eq!(predicate("'level'"), string("level"));
        assert_eq!(predicate("'3'"), string("3"));
        assert_eq!(predicate("'>='"), string(">="));
        assert_eq!(predicate("'>>'"), string(">>"));
    }

    #[test]
    fn a_quoted_operator_joins_nothing() {
        // The quotes say it is a string, and a string in an operator's place
        // is no operator.
        for input in ["level '==' time", "level '>>' time"] {
            assert!(
                not_a_predicate(input).contains("expected an operator"),
                "`{input}`: {}",
                not_a_predicate(input)
            );
        }
        // Nor does quoting make an operand into an operator's operand.
        assert_eq!(
            not_a_predicate("'!'level"),
            "expected an operator, found `level`"
        );
    }

    #[test]
    fn a_predicate_needs_no_parentheses_around_the_whole_of_it() {
        // The arguments a command is handed are a predicate, rather than one
        // argument which holds one.
        assert_eq!(
            predicate("level == time & span >> target"),
            predicate("((level == time) & (span >> target))")
        );
        assert_eq!(predicate("!level"), predicate("(!level)"));
    }

    #[test]
    fn no_arguments_at_all_are_no_predicate() {
        assert_eq!(
            not_a_predicate(""),
            "expected a predicate, found the end of the arguments"
        );
    }

    #[test]
    fn parens_around_a_predicate_leave_it_as_it_was() {
        // Which is what makes a predicate writable as an operand of another.
        assert_eq!(predicate("(level)"), column(Column::Level));
        assert_eq!(predicate("(((level)))"), column(Column::Level));
    }

    #[test]
    fn a_bang_before_a_predicate_negates_it() {
        // The parser cuts `!` off the word after it, so the parens hold two
        // arguments whether or not there is a space in there.
        let negated = Predicate::Not(Box::new(column(Column::Level)));
        assert_eq!(predicate("(!level)"), negated);
        assert_eq!(predicate("(! level)"), negated);
    }

    #[test]
    fn an_operator_between_two_predicates_joins_them() {
        assert_eq!(
            predicate("(time >= span)"),
            binary(column(Column::Time), Symbol::Gte, column(Column::Span))
        );
        assert_eq!(predicate("(time>=span)"), predicate("(time >= span)"));
    }

    #[test]
    fn a_word_is_no_operator() {
        // Every operator is a run of symbols, so a word between two operands
        // is an operand itself -- one too many.
        assert!(
            not_a_predicate("message contains target").contains("expected an operator"),
            "{}",
            not_a_predicate("message contains target")
        );
    }

    #[test]
    fn starting_with_text_is_one_operator_not_holding_text_and_a_stray_symbol() {
        assert_eq!(
            predicate("message>>>target"),
            binary(
                column(Column::Message),
                Symbol::StartsWith,
                column(Column::Target)
            )
        );
        assert_eq!(
            predicate("message >>> x & level").to_string(),
            "(message >>> \"x\") & level"
        );
    }

    #[test]
    fn holding_text_is_an_operator_like_the_comparisons() {
        // It binds as tightly as they do, and takes what they take.
        assert_eq!(
            predicate("(message >> target)"),
            binary(
                column(Column::Message),
                Symbol::Contains,
                column(Column::Target)
            )
        );
    }

    #[test]
    fn a_predicate_is_built_out_of_predicates() {
        assert_eq!(
            predicate("((!level) & (time == date))"),
            binary(
                Predicate::Not(Box::new(column(Column::Level))),
                Symbol::And,
                binary(column(Column::Time), Symbol::EqEq, column(Column::Date))
            )
        );
    }

    #[test]
    fn not_binds_tighter_than_the_operators_around_it() {
        // `!` takes the operand after it and nothing more, so both sides of
        // the `&` are negated columns rather than the `&` being negated.
        assert_eq!(
            predicate("(!level & !time)"),
            binary(
                Predicate::Not(Box::new(column(Column::Level))),
                Symbol::And,
                Predicate::Not(Box::new(column(Column::Time)))
            )
        );
        // Which is why negating a comparison is what parens are for: `!` on
        // its own would take the column and leave the comparison holding a
        // predicate.
        assert_eq!(
            predicate("(!(level == time))"),
            Predicate::Not(Box::new(binary(
                column(Column::Level),
                Symbol::EqEq,
                column(Column::Time)
            )))
        );
        assert!(
            not_a_predicate("(!level == time)").contains("compares two columns"),
            "{}",
            not_a_predicate("(!level == time)")
        );
    }

    #[test]
    fn one_connective_chains_and_reads_left_to_right() {
        let cmp = |lhs, rhs| binary(column(lhs), Symbol::EqEq, column(rhs));
        assert_eq!(
            predicate("(level == time & span == target & message == date)"),
            binary(
                binary(
                    cmp(Column::Level, Column::Time),
                    Symbol::And,
                    cmp(Column::Span, Column::Target)
                ),
                Symbol::And,
                cmp(Column::Message, Column::Date)
            )
        );
    }

    #[test]
    fn two_connectives_have_to_say_which_of_them_comes_first() {
        // The one tie precedence leaves: `&` and `|` bind equally tightly, so
        // reading them left to right would pick a meaning the line does not
        // carry.
        let error = not_a_predicate("(level == time & span == target | date == message)");
        assert!(error.contains("parentheses"), "{error}");
        // And the parens settle it, either way round.
        assert!(
            predicate("((level == time & span == target) | date == message)")
                != predicate("(level == time & (span == target | date == message))")
        );
    }

    #[test]
    fn a_connective_joins_predicates_and_a_comparison_compares_columns() {
        // Each says which side is the wrong kind, since either can be.
        assert_eq!(
            not_a_predicate("(level == time == span)"),
            "`==` compares two columns, and its left side is a predicate"
        );
        assert_eq!(
            not_a_predicate("(level == (time == span))"),
            "`==` compares two columns, and its right side is a predicate"
        );
        // A literal is true of every event, so joining one to a predicate
        // narrows nothing; the error says which kind of literal it found,
        // since an unknown word is a string and a column name typed wrong is
        // an unknown word.
        assert_eq!(
            not_a_predicate("3 & level == time"),
            "`&` joins two predicates, and its left side is the number `3`, which is true of every event"
        );
        assert_eq!(
            not_a_predicate("level == time & origin"),
            "`&` joins two predicates, and its right side is the string `origin`, which is true of every event"
        );
    }

    #[test]
    fn a_column_on_its_own_is_a_predicate_a_connective_takes() {
        // A column is both a value to compare and, alone, the predicate "the
        // event has one", so it is the one atom a connective accepts: `span &
        // level >= warn` is the events in a span which are also warnings.
        assert_eq!(
            predicate("span & level"),
            binary(column(Column::Span), Symbol::And, column(Column::Level))
        );
        assert_eq!(
            predicate("span & level >= warn"),
            binary(
                column(Column::Span),
                Symbol::And,
                binary(column(Column::Level), Symbol::Gte, string("warn"))
            )
        );
        assert_eq!(
            predicate("(level == time) | date"),
            binary(
                binary(column(Column::Level), Symbol::EqEq, column(Column::Time)),
                Symbol::Or,
                column(Column::Date)
            )
        );
    }

    #[test]
    fn an_operator_which_joins_nothing_is_no_operator_here() {
        // `@` and `=>` are symbols the line can hold but no predicate can, and
        // `!` takes one predicate rather than two.
        for input in ["(level @ time)", "(level => time)", "(level ! time)"] {
            assert!(
                not_a_predicate(input).contains("joins no two predicates"),
                "`{input}`: {}",
                not_a_predicate(input)
            );
        }
        // A run of symbols spelling no operator at all says the same thing,
        // rather than that it is unknown.
        assert_eq!(
            not_a_predicate("(level && time)"),
            "`&&` joins no two predicates"
        );
    }

    #[test]
    fn and_eq_and_or_eq_are_no_operators_in_a_predicate() {
        // They mean something only at the front of a `filter` line, so the
        // message says where they belong rather than only that they are wrong
        // here.
        for input in ["level &= time", "level |= time"] {
            assert!(
                not_a_predicate(input).contains("can only come first"),
                "`{input}`: {}",
                not_a_predicate(input)
            );
        }
        assert_eq!(
            not_a_predicate("&= level"),
            "expected a predicate, found operator `&=`"
        );
    }

    #[test]
    fn an_operator_where_a_predicate_belongs_is_reported_as_one() {
        // `no column named `>=`` would be true and useless: `>=` is not a
        // misspelled column.
        assert_eq!(
            not_a_predicate(">="),
            "expected a predicate, found operator `>=`"
        );
        assert!(not_a_predicate("(>= level)").contains("expected a predicate"));
    }

    #[test]
    fn a_predicate_prints_the_way_it_was_typed() {
        // Spaced out as the parser reads it rather than as it happened to be
        // typed: the status bar shows what is being filtered by, not a
        // transcript of the line.
        assert_eq!(predicate("level").to_string(), "level");
        assert_eq!(predicate("!level").to_string(), "!level");
        assert_eq!(predicate("level>=3").to_string(), "level >= 3");
        // A range is one value, and written without spaces as one.
        assert_eq!(predicate("line<<1 ..= 5").to_string(), "line << 1..=5");
        assert_eq!(
            predicate("level << info .. warn").to_string(),
            "level << \"info\"..\"warn\""
        );
        assert_eq!(
            predicate("message >> timeout & level >= warn").to_string(),
            "(message >> \"timeout\") & (level >= \"warn\")"
        );
    }

    #[test]
    fn every_compound_operand_is_written_in_parentheses() {
        // More than the parser asks for: the shape of a filter is then there
        // to be read, rather than worked out from what binds tighter than
        // what.
        assert_eq!(
            predicate("level == time & span >> target").to_string(),
            "(level == time) & (span >> target)"
        );
        assert_eq!(
            predicate("!(level == time)").to_string(),
            "!(level == time)"
        );
        assert_eq!(
            predicate("!level & !time").to_string(),
            "(!level) & (!time)"
        );
    }

    #[test]
    fn the_outermost_predicate_needs_no_parentheses() {
        // It has nothing around it to be read as part of, so brackets there
        // would only pile up every time a predicate went through here.
        assert_eq!(predicate("(((level)))").to_string(), "level");
        assert_eq!(
            predicate("((level == time) & (span >> target))").to_string(),
            "(level == time) & (span >> target)"
        );
    }

    #[test]
    fn a_chain_of_one_connective_keeps_the_shape_it_was_read_with() {
        // A chain reads left to right, and the parentheses say so: the two
        // trees below are different, and printing both the same way would
        // lose one.
        assert_eq!(
            predicate("level == time & span == target & date == message").to_string(),
            "((level == time) & (span == target)) & (date == message)"
        );
        assert_eq!(
            predicate("level == time & (span == target & date == message)").to_string(),
            "(level == time) & ((span == target) & (date == message))"
        );
    }

    #[test]
    fn a_string_is_always_quoted_and_a_column_or_a_number_never_is() {
        // The quotes are what says which atoms are text: `level == warn`
        // compares a column against a word, and only the quotes in
        // `level == "warn"` show which is which.
        assert_eq!(string("timeout").to_string(), "\"timeout\"");
        assert_eq!(string("1.2.3").to_string(), "\"1.2.3\"");
        assert_eq!(string("a b").to_string(), "\"a b\"");
        assert_eq!(string("").to_string(), "\"\"");
        assert_eq!(column(Column::Level).to_string(), "level");
        assert_eq!(number(3.0).to_string(), "3");
        assert_eq!(number(-1.5).to_string(), "-1.5");
    }

    #[test]
    fn a_string_holding_a_quote_is_written_with_the_other_kind() {
        // The quote which is not in the string needs no escape, so it is the
        // one the string is written with.
        assert_eq!(string("it's").to_string(), "\"it's\"");
        assert_eq!(string("say \"no\"").to_string(), "'say \"no\"'");
        // A string holding both has to escape one of them, and a string
        // holding a newline writes it as an escape rather than as a second
        // line of status bar.
        assert_eq!(string("it's \"here\"").to_string(), r#""it's \"here\"""#);
        assert_eq!(string("a\nb").to_string(), r#""a\nb""#);
        assert_eq!(string("a\\b").to_string(), r#""a\\b""#);
    }

    #[test]
    fn an_operand_is_named_in_an_error_with_its_escapes_written_back() {
        // The `Display` which describes an atom for an error message, as
        // against the `write` which spells it as a line: a newline in the
        // string would otherwise be a newline in the message.
        assert_eq!(
            Atom::String("a\nb".to_owned()).to_string(),
            r"the string `a\nb`"
        );
        assert_eq!(
            Atom::String("a\\b".to_owned()).to_string(),
            r"the string `a\\b`"
        );
        assert_eq!(
            Atom::String("it's".to_owned()).to_string(),
            "the string `it's`"
        );
    }

    #[test]
    fn a_printed_predicate_reads_back_as_the_one_it_was() {
        // What the round trip is for: the status bar shows a line the user
        // could have typed, so whatever comes out has to mean what went in.
        for input in [
            "level",
            "!level",
            "'level'",
            "message >> 'a b'",
            "level >= -1.5",
            "!(level == time)",
            "level == time & span >> target & date == message",
            "(level == time & span >> target) | date == message",
            "level == time & (span >> target | date == message)",
            "!(level == time) & !target",
            "line << 1 .. 5",
            "field(count) << -1.5 ..= 3 & level",
            "level << info..=warn",
            "info..=warn >> level",
            r#"message << 'a b'..'it\'s'"#,
            // The strings which only read back because of the escapes.
            r#"message >> 'it\'s'"#,
            r#"message >> 'a\nb'"#,
            r#"message >> 'a\\b'"#,
            r#"message >> "it's \"here\"""#,
        ] {
            let parsed = predicate(input);
            assert_eq!(predicate(&parsed.to_string()), parsed, "{input}");
        }
    }

    #[test]
    fn an_argument_of_the_wrong_shape_is_no_predicate() {
        // Nothing to test, a pair, a pair inside a group, and an operator
        // with nothing after it.
        for input in ["()", "n: v", "(a: b)", "(level ==)", "(!)"] {
            assert!(
                not_a_predicate(input).contains("expected a"),
                "`{input}`: {}",
                not_a_predicate(input)
            );
        }
    }

    /// The predicate a line reads as against
    /// [`grouped_model`](crate::cmd::cmds::grouped_model), whose groups
    /// `group(id)` names.
    fn grouped(input: &str) -> Result<String, String> {
        Predicate::parse(&args(input), &crate::cmd::cmds::grouped_model())
            .map(|p| p.to_string())
            .map_err(|e| e.message().to_owned())
    }

    #[test]
    fn a_group_is_any_of_its_fields() {
        // Compared, a comparison with each field in alphabetical order, any
        // of which will do.
        assert_eq!(
            grouped("group(foo.2) == 1").unwrap(),
            "(field(a) == 1) | (field(y) == 1)"
        );
        assert_eq!(
            grouped("level != g(load)").unwrap(),
            "(level != field(path)) | (level != field(size))"
        );
        // Alone, an event which has any of them.
        assert_eq!(grouped("group(foo.2)").unwrap(), "field(a) | field(y)");
        assert_eq!(
            grouped("!group(load)").unwrap(),
            "!(field(path) | field(size))"
        );
        // A group of one field is that field.
        assert_eq!(grouped("group(foo.1) >> 3").unwrap(), "field(x) >> 3");
        assert_eq!(grouped("group(.1) & level").unwrap(), "field(z) & level");
        // On both sides, one comparison for each pair.
        assert_eq!(
            grouped("group(foo.2) < group(load)").unwrap(),
            "(((field(a) < field(path)) | (field(a) < field(size))) | (field(y) < field(path))) | (field(y) < field(size))"
        );
        assert_eq!(
            grouped("group(load) << 1..5").unwrap(),
            "(field(path) << 1..5) | (field(size) << 1..5)"
        );
    }

    #[test]
    fn a_group_in_parentheses_is_still_a_group() {
        // A column in parentheses is still a column to compare, and a group
        // has to be the same, or `x == (group(a))` would compare with a
        // predicate.
        assert_eq!(
            grouped("(group(load)) == 1").unwrap(),
            "(field(path) == 1) | (field(size) == 1)"
        );
        assert_eq!(
            grouped("(group(load))").unwrap(),
            "field(path) | field(size)"
        );
    }

    #[test]
    fn a_group_is_compared_the_way_a_column_is() {
        assert_eq!(
            grouped("level << group(load)").unwrap(),
            "(level << field(path)) | (level << field(size))"
        );
        assert_eq!(
            grouped("group(load) .. 3").unwrap_err(),
            "`..` makes a range out of two numbers or strings, and its left side is the group `load`"
        );
        assert_eq!(
            grouped("group(nope) == 1").unwrap_err(),
            "no group of events with the id `nope`"
        );
        // Before any events have been read there is no group at all.
        assert_eq!(
            not_a_predicate("group(load)"),
            "no group of events with the id `load`"
        );
    }

    #[test]
    fn out_takes_a_column_and_a_number() {
        assert_eq!(
            predicate("out(level)"),
            Predicate::Out(Out {
                column: Column::Level,
                n: None
            })
        );
        assert_eq!(
            predicate("!out(field(count), 3) & level"),
            Predicate::and(
                Predicate::Not(Box::new(Predicate::Out(Out {
                    column: Column::Field("count".to_owned()),
                    n: Some(3.0)
                }))),
                column(Column::Level)
            )
        );
        for input in ["out(level)", "out(field(count), 1.5) | !out(message)"] {
            assert_eq!(predicate(&predicate(input).to_string()), predicate(input));
        }
        assert_eq!(
            predicate("out(level, 3) & level").to_string(),
            "out(level, 3) & level"
        );
    }

    #[test]
    fn out_is_a_predicate_and_not_a_value() {
        assert_eq!(
            not_a_predicate("out(level) == 3"),
            "`==` compares two columns, and its left side is a predicate"
        );
        assert_eq!(
            not_a_predicate("out(nonesuch)"),
            "no column named `nonesuch`"
        );
        assert_eq!(
            not_a_predicate("out(level, many)"),
            "`out` takes a number after its column, found atomic argument: `many`"
        );
        assert!(not_a_predicate("out()").contains("takes a column"));
        assert!(not_a_predicate("out(level, 1, 2)").contains("takes a column"));
        assert_eq!(
            grouped("out(group(load))").unwrap_err(),
            "`out` takes a column, and not the group `load`"
        );
    }

    /// A filter with its window moved, written back out.
    fn windowed(filter: &str, path: Option<&str>) -> String {
        let filter = (!filter.is_empty()).then(|| predicate(filter));
        Predicate::with_span_window(filter, path).map_or_else(String::new, |p| p.to_string())
    }

    #[test]
    fn a_window_is_a_span_prefix_the_whole_filter_is_held_to() {
        let window = |filter: &str| predicate(filter).span_window();
        assert_eq!(window("span >>> 'a|>b'"), Some("a.0 |> b.0".to_owned()));
        assert_eq!(window("level == info & span >>> a"), Some("a.0".to_owned()));
        // Neither holds every event to the span.
        assert_eq!(window("level == info | span >>> a"), None);
        assert_eq!(window("!(span >>> a)"), None);
        // The spans `a` starts with, not the spans starting with it.
        assert_eq!(window("a >>> span"), None);
        assert_eq!(window("span == a"), None);
    }

    #[test]
    fn a_window_is_moved_where_it_is_and_the_rest_left_alone() {
        // Compared as the parser writes the line it reads, so that the shape
        // of the conjunction is checked and not only its text.
        let written = |filter: &str| predicate(filter).to_string();
        assert_eq!(
            windowed("level == info & span >>> a & line > 3", Some("a |> b")),
            written("(level == info & span >>> 'a |> b') & line > 3")
        );
        assert_eq!(
            windowed("level == info", Some("a")),
            written("level == info & span >>> a")
        );
        assert_eq!(windowed("", Some("a")), written("span >>> a"));
        // A second window would narrow the first, so it goes.
        assert_eq!(
            windowed("span >>> a & span >>> b", Some("c")),
            written("span >>> c")
        );
        assert_eq!(
            windowed("span >>> a & level == info", None),
            written("level == info")
        );
        assert_eq!(windowed("span >>> a", None), "");
    }
}
