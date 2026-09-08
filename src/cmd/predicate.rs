use std::fmt;

use crate::{
    cmd::args::{ParsedArg, Symbol, is_symbol},
    model::Column,
};

/// A test an event either passes or fails, written as an atom, or as an
/// operator applied to predicates: `!level`, `level >= 3 & message >> x`.
#[derive(Clone, Debug, PartialEq)]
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
}

/// The leaf of a predicate.
#[derive(Clone, Debug, PartialEq)]
pub enum Atom {
    /// A column, standing for the value that column takes in the event.
    Column(Column),
    Number(f64),
    String(String),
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

/// Written for the errors which name an operand, so that they can say what
/// kind of thing it was as well as what it said.
impl fmt::Display for Atom {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Atom::Column(column) => write!(f, "the column `{column}`"),
            Atom::Number(number) => write!(f, "the number `{number}`"),
            Atom::String(string) => write!(f, "the string `{string}`"),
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
    pub fn parse(args: &[ParsedArg]) -> Result<Predicate, String> {
        let (predicate, rest) = Predicate::connective(args)?;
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
    fn connective(args: &[ParsedArg]) -> Result<(Predicate, &[ParsedArg]), String> {
        let (mut lhs, mut rest) = Predicate::comparison(args)?;
        let mut chained: Option<Symbol> = None;

        while let Some((op, tail)) = Predicate::operator(rest, false) {
            if let Some(first) = &chained
                && *first != op
            {
                return Err(format!(
                    "`{first}` and `{op}` bind equally tightly, so which of them comes first has to be written with parentheses"
                ));
            }

            let (rhs, tail) = Predicate::comparison(tail)?;
            check_operand(&op, "left", &lhs)?;
            check_operand(&op, "right", &rhs)?;
            lhs = Predicate::Binary(Box::new(lhs), op.clone(), Box::new(rhs));
            chained = Some(op);
            rest = tail;
        }

        Ok((lhs, rest))
    }

    /// `p`, `p == p`: a comparison takes a column on either side, so a chain
    /// of them can only be a mistake -- it is read left to right and rejected
    /// by that rule, which says more than refusing to read it would.
    fn comparison(args: &[ParsedArg]) -> Result<(Predicate, &[ParsedArg]), String> {
        let (mut lhs, mut rest) = Predicate::unary(args)?;

        while let Some((op, tail)) = Predicate::operator(rest, true) {
            let (rhs, tail) = Predicate::unary(tail)?;
            check_operand(&op, "left", &lhs)?;
            check_operand(&op, "right", &rhs)?;
            lhs = Predicate::Binary(Box::new(lhs), op, Box::new(rhs));
            rest = tail;
        }

        Ok((lhs, rest))
    }

    /// `!p`, or an operand on its own. The tightest binding there is, so `!`
    /// takes the one operand after it: negating a comparison needs the
    /// parentheses of `!(a == b)`.
    fn unary(args: &[ParsedArg]) -> Result<(Predicate, &[ParsedArg]), String> {
        match args {
            [ParsedArg::Atom(op, false), rest @ ..] if op.parse::<Symbol>() == Ok(Symbol::Not) => {
                let (predicate, rest) = Predicate::unary(rest)?;
                Ok((Predicate::Not(Box::new(predicate)), rest))
            }
            [arg, rest @ ..] => Ok((Predicate::operand(arg)?, rest)),
            [] => Err("expected a predicate, found the end of the arguments".to_owned()),
        }
    }

    /// A column, or a parenthesised predicate -- which is where precedence
    /// starts again from the loosest binding.
    fn operand(arg: &ParsedArg) -> Result<Predicate, String> {
        match arg {
            ParsedArg::Atom(name, quoted) => {
                // An operator lands here when it is used where a predicate
                // was expected, and `no column named `>=`` would say the
                // wrong thing about it. Quoted, the same characters are a
                // string like any other.
                if !quoted && !name.is_empty() && name.chars().all(is_symbol) {
                    return Err(format!("expected a predicate, found operator `{name}`"));
                }
                Ok(Predicate::Atom(Atom::parse(name, *quoted)))
            }
            ParsedArg::Group(args) => Predicate::parse(args),
            ParsedArg::Pair(..) => Err(format!("expected a predicate, found {arg}")),
        }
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
}

/// The operator one argument reads as, if it is one an operator can be
/// written with.
fn parse_operator(arg: &ParsedArg) -> Result<Symbol, String> {
    // A quoted atom is a string, so `'&'` joins nothing -- it is a value to
    // compare against, in an operator's place.
    let ParsedArg::Atom(op, false) = arg else {
        return Err(format!("expected an operator, found {arg}"));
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
        | Symbol::And
        | Symbol::Or => Ok(symbol),
        Symbol::At | Symbol::RightArrow | Symbol::Not => {
            Err(format!("`{op}` joins no two predicates"))
        }
        // A run of symbols was written to be an operator, whether or not it
        // spells one; a word was not.
        Symbol::Unknown(_) if !op.is_empty() && op.chars().all(is_symbol) => {
            Err(format!("`{op}` joins no two predicates"))
        }
        Symbol::Unknown(_) => Err(format!("expected an operator, found `{op}`")),
    }
}

/// Whether the operator compares two values, or joins two predicates. Which it
/// is decides both how tightly it binds and what it takes on either side.
fn compares(symbol: &Symbol) -> bool {
    !matches!(symbol, Symbol::And | Symbol::Or)
}

/// A comparison compares two values and a connective joins two predicates;
/// neither reads the other's operands. `(a == b) == c` would compare two
/// answers, and `level & target` would join two values.
fn check_operand(symbol: &Symbol, side: &str, operand: &Predicate) -> Result<(), String> {
    match (compares(symbol), operand) {
        (true, Predicate::Atom(_)) | (false, Predicate::Not(_) | Predicate::Binary(..)) => Ok(()),
        (true, _) => Err(format!(
            "`{symbol}` compares two columns, and its {side} side is a predicate"
        )),
        (false, Predicate::Atom(atom)) => Err(format!(
            "`{symbol}` joins two predicates, and its {side} side is {atom}"
        )),
    }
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
        Predicate::parse(&args(input)).unwrap_or_else(|e| panic!("`{input}` is no predicate: {e}"))
    }

    /// Why a line is no predicate.
    fn not_a_predicate(input: &str) -> String {
        match Predicate::parse(&args(input)) {
            Ok(p) => panic!("`{input}` reads as a predicate: {p:?}"),
            Err(e) => e,
        }
    }

    fn column(column: Column) -> Predicate {
        Predicate::Atom(Atom::Column(column))
    }

    fn number(number: f64) -> Predicate {
        Predicate::Atom(Atom::Number(number))
    }

    fn string(string: &str) -> Predicate {
        Predicate::Atom(Atom::String(string.to_owned()))
    }

    fn binary(lhs: Predicate, op: Symbol, rhs: Predicate) -> Predicate {
        Predicate::Binary(Box::new(lhs), op, Box::new(rhs))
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
        assert_eq!(predicate("thread"), string("thread"));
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
        assert_eq!(predicate("1..2"), string("1..2"));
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
    fn a_comparison_binds_tighter_than_a_connective() {
        // The parens the same predicate needed before this precedence
        // existed, and does not need now.
        assert_eq!(
            predicate("(level == time & span >> target)"),
            predicate("((level == time) & (span >> target))")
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
            not_a_predicate("(level & time)"),
            "`&` joins two predicates, and its left side is the column `level`"
        );
        assert_eq!(
            not_a_predicate("((level == time) & date)"),
            "`&` joins two predicates, and its right side is the column `date`"
        );
        assert_eq!(
            not_a_predicate("(level == time == span)"),
            "`==` compares two columns, and its left side is a predicate"
        );
        assert_eq!(
            not_a_predicate("(level == (time == span))"),
            "`==` compares two columns, and its right side is a predicate"
        );
        // A literal is an atom too, and the error says which kind it found.
        assert_eq!(
            not_a_predicate("3 & level == time"),
            "`&` joins two predicates, and its left side is the number `3`"
        );
        assert_eq!(
            not_a_predicate("level == time & thread"),
            "`&` joins two predicates, and its right side is the string `thread`"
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
}
