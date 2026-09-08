use std::{convert::Infallible, fmt, str::FromStr};

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedArg {
    /// A single word, number, or quoted string. The flag says whether it was
    /// quoted, which is the only thing left of the quotes: `'level'` is a
    /// string where `level` is the name of a column.
    Atom(String, bool),
    /// A sequence of args delimited by parens.
    Group(Vec<ParsedArg>),
    /// A colon-separated pair: `name: value`.
    Pair(String, String),
}

impl fmt::Display for ParsedArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParsedArg::Atom(s, _) => write!(f, "atomic argument: `{s}`"),
            ParsedArg::Group(args) => {
                f.write_str("grouped argument: `(")?;
                for (i, a) in args.iter().enumerate() {
                    if i != 0 {
                        f.write_str(", ")?;
                    }
                    a.fmt(f)?;
                }
                f.write_str(")`")
            }
            ParsedArg::Pair(n, s) => write!(f, "named argument: `{n}: {s}`"),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Symbol {
    EqEq,
    NotEq,
    Gt,
    Lt,
    Gte,
    Lte,
    RightArrow,
    At,
    Not,
    Contains,
    And,
    Or,
    /// A run of symbol characters which spells none of the above, kept as it
    /// was typed so that whoever rejects it can say what it was.
    Unknown(String),
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Symbol::EqEq => "==",
            Symbol::NotEq => "!=",
            Symbol::Gt => ">",
            Symbol::Lt => "<",
            Symbol::Gte => ">=",
            Symbol::Lte => "<=",
            Symbol::RightArrow => "=>",
            Symbol::At => "@",
            Symbol::Not => "!",
            Symbol::Contains => ">>",
            Symbol::And => "&",
            Symbol::Or => "|",
            Symbol::Unknown(s) => s,
        })
    }
}

/// The inverse of the `Display` impl above: a symbol is read back from the way
/// it prints and from nothing else, and anything else at all -- a run of
/// symbols spelling no operator, but a word or an empty string just as much --
/// is [`Symbol::Unknown`], so there is nothing here to fail on.
impl FromStr for Symbol {
    type Err = Infallible;

    fn from_str(s: &str) -> Result<Symbol, Infallible> {
        Ok(match s {
            "==" => Symbol::EqEq,
            "!=" => Symbol::NotEq,
            ">" => Symbol::Gt,
            "<" => Symbol::Lt,
            ">=" => Symbol::Gte,
            "<=" => Symbol::Lte,
            "=>" => Symbol::RightArrow,
            "@" => Symbol::At,
            "!" => Symbol::Not,
            ">>" => Symbol::Contains,
            "&" => Symbol::And,
            "|" => Symbol::Or,
            _ => Symbol::Unknown(s.to_owned()),
        })
    }
}

/// The characters a [`Symbol`] is spelled with. A run of them is one atom,
/// needing no whitespace between it and the word on either side, so
/// `level>=warn` is the three arguments `level >= warn` is.
pub(super) fn is_symbol(c: char) -> bool {
    matches!(c, '!' | '=' | '<' | '>' | '@' | '&' | '|')
}

pub fn parse_args(input: &str) -> Result<Vec<ParsedArg>, String> {
    let mut result = Vec::new();
    let mut state_stack = Vec::new();
    let mut state = None;
    let mut quoted = None;

    macro_rules! push {
        ($n:ident : $s:ident) => {
            match state_stack.last_mut() {
                Some(ParsedArg::Group(v)) => v.push(ParsedArg::Pair($n, $s)),
                None => result.push(ParsedArg::Pair($n, $s)),
                _ => unreachable!(),
            }
        };
        ($s:ident, $q:expr) => {
            match state_stack.last_mut() {
                Some(ParsedArg::Group(v)) => v.push(ParsedArg::Atom($s, $q)),
                None => result.push(ParsedArg::Atom($s, $q)),
                _ => unreachable!(),
            }
        };
        () => {
            let g = state_stack.pop().unwrap();
            match state_stack.last_mut() {
                Some(ParsedArg::Group(v)) => v.push(g),
                None => result.push(g),
                _ => unreachable!(),
            }
        };
    }

    for c in input.chars().chain([' ']) {
        match state {
            None => match c {
                c if c.is_alphanumeric() => {
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                '+' | '-' => {
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                c if is_symbol(c) => {
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                '(' => {
                    state_stack.push(ParsedArg::Group(Vec::new()));
                    state = None;
                }
                ')' if !state_stack.is_empty() => {
                    push!();
                    state = None;
                }
                c if c.is_whitespace() || c == ',' => {
                    // ignore ws
                }
                '\'' | '"' => {
                    state = Some(ParsedArg::Atom(String::new(), true));
                    quoted = Some(c);
                }
                _ => {
                    return Err(format!(
                        "Unexpected character in arguments: `{c}` (found: {result:?}, {state:?})"
                    ));
                }
            },
            Some(ParsedArg::Atom(mut s, was_quoted)) => match c {
                '\'' | '"' => match quoted {
                    None => {
                        push!(s, was_quoted);
                        state = Some(ParsedArg::Atom(String::new(), true));
                        quoted = Some(c);
                    }
                    Some(q @ '\'' | q @ '"') => {
                        if c == q {
                            push!(s, was_quoted);
                            quoted = None;
                            state = None;
                        } else {
                            s.push(c);
                            state = Some(ParsedArg::Atom(s, was_quoted));
                        }
                    }
                    _ => unreachable!(),
                },
                c if quoted.is_some() => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s, was_quoted));
                }
                ':' => {
                    state = Some(ParsedArg::Pair(s, String::new()));
                }
                '(' => {
                    push!(s, was_quoted);
                    state_stack.push(ParsedArg::Group(Vec::new()));
                    state = None;
                }
                ')' if !state_stack.is_empty() => {
                    push!(s, was_quoted);
                    push!();
                    state = None;
                }
                // An atom is a run of one kind of character, so its last one
                // says which kind it is, and the first character of the other
                // kind ends it. Whitespace between the two is allowed, not
                // needed.
                c if is_symbol(c) && !s.ends_with(is_symbol) => {
                    push!(s, was_quoted);
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                // A sign begins a word here for the reason it begins one at
                // the start of an argument: `time>-1` is `time`, `>`, `-1`.
                c if s.ends_with(is_symbol) && (c.is_alphanumeric() || c == '+' || c == '-') => {
                    push!(s, was_quoted);
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                c if is_symbol(c) => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s, was_quoted));
                }
                c if c.is_alphanumeric() => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s, was_quoted));
                }
                // `.` carries on a word -- a number, a version, a dotted name
                // -- but it starts neither a word nor a run of symbols, so
                // after one it is as unexpected as it is at the start of an
                // argument.
                '.' if !s.ends_with(is_symbol) => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s, was_quoted));
                }
                c if c.is_whitespace() || c == ',' => {
                    push!(s, was_quoted);
                    state = None;
                }
                _ => {
                    return Err(format!(
                        "Unexpected character in arguments: `{c}` (found: {result:?}, {:?})",
                        ParsedArg::Atom(s, was_quoted)
                    ));
                }
            },
            Some(ParsedArg::Group(_)) => unreachable!(),
            Some(ParsedArg::Pair(n, mut s)) => match c {
                '\'' | '"' => match quoted {
                    None => {
                        if s.is_empty() {
                            quoted = Some(c);
                            state = Some(ParsedArg::Pair(n, s));
                        } else {
                            push!(n: s);
                            state = Some(ParsedArg::Atom(String::new(), true));
                            quoted = Some(c)
                        }
                    }
                    Some(q @ '\'' | q @ '"') => {
                        if c == q {
                            push!(n: s);
                            quoted = None;
                            state = None;
                        } else {
                            s.push(c);
                            state = Some(ParsedArg::Pair(n, s));
                        }
                    }
                    _ => unreachable!(),
                },
                c if quoted.is_some() => {
                    s.push(c);
                    state = Some(ParsedArg::Pair(n, s));
                }
                // The value is one atom, and a run of symbols is one atom,
                // so `n: >=` is a pair -- but the word after that run is the
                // next argument rather than more of the value.
                c if is_symbol(c) && (s.is_empty() || s.ends_with(is_symbol)) => {
                    s.push(c);
                    state = Some(ParsedArg::Pair(n, s));
                }
                c if is_symbol(c) => {
                    push!(n: s);
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                c if s.ends_with(is_symbol) && (c.is_alphanumeric() || c == '+' || c == '-') => {
                    push!(n: s);
                    state = Some(ParsedArg::Atom(c.to_string(), false));
                }
                c if c.is_alphanumeric() => {
                    s.push(c);
                    state = Some(ParsedArg::Pair(n, s));
                }
                '.' if !s.ends_with(is_symbol) => {
                    s.push(c);
                    state = Some(ParsedArg::Pair(n, s));
                }
                '(' => {
                    if s.is_empty() {
                        return Err(format!(
                            "Expected an atom (quoted or unquoted) after `:`, found `(`"
                        ));
                    } else {
                        push!(n: s);
                        state_stack.push(ParsedArg::Group(Vec::new()));
                        state = None;
                    }
                }
                ')' if !state_stack.is_empty() && !s.is_empty() => {
                    push!(n: s);
                    push!();
                    state = None;
                }
                c if c.is_whitespace() || c == ',' => {
                    if s.is_empty() {
                        // ignore ws
                        state = Some(ParsedArg::Pair(n, s));
                    } else {
                        push!(n: s);
                        state = None;
                    }
                }
                _ => {
                    return Err(format!(
                        "Unexpected character in arguments: `{c}` (found: {result:?}, {:?})",
                        ParsedArg::Pair(n, s)
                    ));
                }
            },
        }
    }

    if let Some(ParsedArg::Pair(..)) = state {
        return Err(format!(
            "Expected an atom (quoted or unquoted) after `:`, found end of arguments (found: {result:?}, {state:?})"
        ));
    }
    if quoted.is_some() {
        return Err(format!(
            "Unclosed quote in arguments (found: {result:?}, {state:?})"
        ));
    }
    if !state_stack.is_empty() {
        return Err(format!(
            "Unclosed parentheses in arguments (found: {result:?}, {state:?})"
        ));
    }

    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line's arguments parse to, for the lines which are meant to
    /// parse at all.
    fn args(input: &str) -> Vec<ParsedArg> {
        parse_args(input).unwrap_or_else(|e| panic!("`{input}` did not parse: {e}"))
    }

    fn atom(s: &str) -> ParsedArg {
        ParsedArg::Atom(s.to_owned(), false)
    }

    /// The same atom, written with quotes around it.
    fn quoted(s: &str) -> ParsedArg {
        ParsedArg::Atom(s.to_owned(), true)
    }

    fn pair(name: &str, value: &str) -> ParsedArg {
        ParsedArg::Pair(name.to_owned(), value.to_owned())
    }

    fn group(args: Vec<ParsedArg>) -> ParsedArg {
        ParsedArg::Group(args)
    }

    /// Every symbol there is, `Unknown` included. `Symbol` cannot be
    /// iterated, so a variant added without being added here is caught only by
    /// the `Display` match failing to compile.
    fn all_symbols() -> Vec<Symbol> {
        vec![
            Symbol::EqEq,
            Symbol::NotEq,
            Symbol::Gt,
            Symbol::Lt,
            Symbol::Gte,
            Symbol::Lte,
            Symbol::RightArrow,
            Symbol::At,
            Symbol::Not,
            Symbol::Contains,
            Symbol::And,
            Symbol::Or,
            Symbol::Unknown("&&".to_owned()),
        ]
    }

    #[test]
    fn every_symbol_reads_back_from_the_way_it_prints() {
        for symbol in all_symbols() {
            let printed = symbol.to_string();
            assert_eq!(printed.parse::<Symbol>(), Ok(symbol), "`{printed}`");
        }
    }

    #[test]
    fn a_symbol_prints_as_a_run_of_the_characters_it_is_parsed_from() {
        // Anything else would print an operator the line it came from could
        // not have held.
        for symbol in all_symbols() {
            let printed = symbol.to_string();
            assert!(printed.chars().all(is_symbol), "`{printed}`");
            assert_eq!(args(&printed), [atom(&printed)], "`{printed}`");
        }
    }

    #[test]
    fn the_symbols_do_not_share_a_spelling() {
        // Two symbols printing the same characters would make the second one
        // unreachable, and the round trip above would still pass.
        let all = all_symbols();
        for (i, symbol) in all.iter().enumerate() {
            let printed = symbol.to_string();
            assert!(!printed.is_empty());
            assert!(
                !all[..i].iter().any(|s| s.to_string() == printed),
                "duplicate spelling `{printed}`"
            );
        }
    }

    #[test]
    fn a_run_of_symbols_spelling_no_operator_is_unknown() {
        // A single `=` and a doubled `&` are as typeable as the operators
        // are, so what to say about them is left to whoever reads the symbol.
        for input in ["=", "&&", ">=<", "!!"] {
            assert_eq!(
                input.parse::<Symbol>(),
                Ok(Symbol::Unknown(input.to_owned())),
                "`{input}`"
            );
        }
    }

    #[test]
    fn what_is_no_symbol_at_all_is_unknown_too() {
        // Reading a symbol cannot fail, so a caller which cares has to look
        // for `Unknown` rather than for an error.
        for input in ["", " ", "abc", ">= ", "> ="] {
            assert_eq!(
                input.parse::<Symbol>(),
                Ok(Symbol::Unknown(input.to_owned())),
                "`{input}`"
            );
        }
    }

    #[test]
    fn the_atoms_a_line_is_parsed_into_read_back_as_symbols() {
        // The two halves have to agree: what the parser cuts an operator out
        // as is what `Symbol` reads.
        let parsed = args("a>=b!=c");
        assert_eq!(
            parsed,
            [atom("a"), atom(">="), atom("b"), atom("!="), atom("c")]
        );
        assert_eq!("<=".parse::<Symbol>(), Ok(Symbol::Lte));
        assert_eq!("=>".parse::<Symbol>(), Ok(Symbol::RightArrow));
    }

    #[test]
    fn a_line_with_no_arguments_parses_to_none() {
        // What `parse` hands over for a command typed on its own, and for one
        // followed by nothing but the space which would have separated its
        // arguments.
        assert!(args("").is_empty());
        assert!(args("   ").is_empty());
    }

    #[test]
    fn words_are_atoms() {
        assert_eq!(args("a bc"), [atom("a"), atom("bc")]);
    }

    #[test]
    fn the_last_argument_is_kept() {
        // A typed line ends after its last word rather than after a space, so
        // the argument still being built when the input runs out is the usual
        // case, not an edge one.
        assert_eq!(args("one"), [atom("one")]);
        assert_eq!(args("a b"), [atom("a"), atom("b")]);
        assert_eq!(args("n: v"), [pair("n", "v")]);
    }

    #[test]
    fn runs_of_whitespace_separate_without_making_empty_atoms() {
        // Leading space especially: `parse` cuts the command name off the
        // front and hands over everything after it, space included.
        assert_eq!(args("  a \t b  "), [atom("a"), atom("b")]);
    }

    #[test]
    fn an_atom_may_hold_digits_and_dots() {
        // `.` is the one punctuation a bare atom carries, so a number, a
        // version or a dotted name needs no quoting.
        assert_eq!(args("1.5 x.y 2"), [atom("1.5"), atom("x.y"), atom("2")]);
    }

    #[test]
    fn a_run_of_symbols_is_an_atom() {
        // The operators a filter is written with: however many characters one
        // takes, it is one argument.
        assert_eq!(args("="), [atom("=")]);
        assert_eq!(args("!= >= <="), [atom("!="), atom(">="), atom("<=")]);
        assert_eq!(
            args("&& || @ !"),
            [atom("&&"), atom("||"), atom("@"), atom("!")]
        );
    }

    #[test]
    fn every_symbol_character_makes_an_atom_of_its_own() {
        // The whole set, so that adding to it or dropping from it is a change
        // to this list too.
        for c in ["!", "=", "<", ">", "@", "&", "|"] {
            assert_eq!(args(c), [atom(c)], "`{c}`");
        }
    }

    #[test]
    fn whitespace_is_what_separates_two_runs_of_symbols() {
        // Two operators next to each other read as one, so the only way to
        // write them as two is to put a space between them.
        assert_eq!(args(">="), [atom(">=")]);
        assert_eq!(args("> ="), [atom(">"), atom("=")]);
    }

    #[test]
    fn a_word_and_the_symbols_beside_it_are_separate_atoms() {
        // The whole point of the symbols being their own kind of atom: an
        // expression can be typed with no whitespace in it at all.
        assert_eq!(args("a>=b"), [atom("a"), atom(">="), atom("b")]);
        assert_eq!(args("a>=b"), args("a >= b"));
        assert_eq!(args("level!=1.5"), [atom("level"), atom("!="), atom("1.5")]);
        // Including where the line ends on the symbols, which is what the
        // user has typed so far when the run is still being written.
        assert_eq!(args("a>"), [atom("a"), atom(">")]);
    }

    #[test]
    fn a_sign_after_a_run_of_symbols_begins_a_word() {
        // `-` is not one of the symbols; it goes on meaning what it means at
        // the start of an argument, where it begins a word.
        assert_eq!(args("time>-1"), [atom("time"), atom(">"), atom("-1")]);
        assert_eq!(args("time>-1"), args("time > -1"));
    }

    #[test]
    fn symbols_meet_the_rest_of_the_line_without_whitespace_too() {
        assert_eq!(
            args("(a=='x y')"),
            [group(vec![atom("a"), atom("=="), quoted("x y")])]
        );
        assert_eq!(args("'x y'!=b"), [quoted("x y"), atom("!="), atom("b")]);
    }

    #[test]
    fn a_character_an_atom_cannot_hold_is_reported_with_the_character() {
        // Alphanumerics and `.` make a word, and `! = < > @ & |` make a run
        // of symbols; everything else has to be quoted -- the `_` and `-` of
        // field names and flags included.
        for input in ["a_b", "a-b", "src/main.rs", "a;b"] {
            let Err(error) = parse_args(input) else {
                panic!("`{input}` is not made of atom characters");
            };
            assert!(error.contains("Unexpected character"), "{error}");
        }
    }

    #[test]
    fn quotes_make_one_atom_of_several_words() {
        // Either quote character, and the other one inside it is just text.
        assert_eq!(args("'a b'"), [quoted("a b")]);
        assert_eq!(args("\"a b\""), [quoted("a b")]);
        assert_eq!(args("'say \"hi\"'"), [quoted("say \"hi\"")]);
        assert_eq!(args("\"it's\""), [quoted("it's")]);
    }

    #[test]
    fn an_atom_remembers_whether_it_was_quoted() {
        // The same text either way, so the flag is all that is left of the
        // quotes -- and all that whoever reads the atom has to go on.
        assert_eq!(args("a 'a'"), [atom("a"), quoted("a")]);
        assert_eq!(args("'a'a"), [quoted("a"), atom("a")]);
    }

    #[test]
    fn a_quoted_atom_may_hold_what_a_bare_one_cannot() {
        // Which is what quoting is for: a path, a message, a filter.
        assert_eq!(args("'src/main.rs'"), [quoted("src/main.rs")]);
        assert_eq!(args("'a: b, c'"), [quoted("a: b, c")]);
    }

    #[test]
    fn an_empty_quoted_string_is_an_atom() {
        // An empty value is still a value; dropping it would hand the command
        // fewer arguments than were typed.
        assert_eq!(args("'' x"), [quoted(""), atom("x")]);
    }

    #[test]
    fn an_unterminated_quote_is_an_error() {
        // The user is part way through typing, but the line has been run: the
        // quoted text cannot be taken as finished without guessing where it
        // ends.
        for input in ["'abc", "\"a b", "'", "n: 'v"] {
            assert!(parse_args(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn a_colon_makes_a_pair_of_the_words_around_it() {
        // With or without the space after it: the colon is the separator.
        assert_eq!(args("n: v"), [pair("n", "v")]);
        assert_eq!(args("n:v"), [pair("n", "v")]);
    }

    #[test]
    fn a_pair_value_may_be_quoted() {
        assert_eq!(args("n: 'a b'"), [pair("n", "a b")]);
        assert_eq!(args("n:'a b'"), [pair("n", "a b")]);
    }

    #[test]
    fn a_pair_ends_at_its_value() {
        // The word after the value is an argument of its own, not more value.
        assert_eq!(args("n: v w"), [pair("n", "v"), atom("w")]);
        assert_eq!(args("a n: v b"), [atom("a"), pair("n", "v"), atom("b")]);
    }

    #[test]
    fn a_dot_needs_a_word_to_carry_on() {
        // It joins what is on either side of it, so after a run of symbols --
        // which it cannot join -- it is as unexpected as it is at the start of
        // an argument.
        for input in [">.5", ".5", "n: >.5"] {
            let Err(error) = parse_args(input) else {
                panic!("`{input}` starts an atom with `.`");
            };
            assert!(error.contains("Unexpected character"), "{error}");
        }
    }

    #[test]
    fn a_pair_value_may_be_a_run_of_symbols() {
        // A value is one atom, and the run is one atom.
        assert_eq!(args("n: >="), [pair("n", ">=")]);
        assert_eq!(args("n:>="), [pair("n", ">=")]);
        // And it ends where the next argument starts, with or without the
        // whitespace which would have separated them.
        assert_eq!(args("n:>=2"), [pair("n", ">="), atom("2")]);
        assert_eq!(args("n:v>=2"), [pair("n", "v"), atom(">="), atom("2")]);
    }

    #[test]
    fn a_name_with_no_value_after_it_is_an_error() {
        // `n:` is the start of a pair the user has not finished typing, not a
        // pair with nothing in it.
        for input in ["n:", "n: "] {
            assert!(parse_args(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn parens_group_the_arguments_inside_them() {
        assert_eq!(args("(a b)"), [group(vec![atom("a"), atom("b")])]);
        assert_eq!(
            args("x (a b) y"),
            [atom("x"), group(vec![atom("a"), atom("b")]), atom("y")]
        );
    }

    #[test]
    fn a_group_holds_whatever_the_line_around_it_holds() {
        assert_eq!(
            args("(n: v 'a b')"),
            [group(vec![pair("n", "v"), quoted("a b")])]
        );
    }

    #[test]
    fn groups_nest() {
        assert_eq!(
            args("(a (b) (c d))"),
            [group(vec![
                atom("a"),
                group(vec![atom("b")]),
                group(vec![atom("c"), atom("d")]),
            ])]
        );
    }

    #[test]
    fn an_empty_group_is_a_group() {
        // Not the same as no argument at all -- the parens were typed.
        assert_eq!(args("()"), [group(vec![])]);
    }

    #[test]
    fn an_unclosed_group_is_an_error() {
        // Everything inside it would otherwise be lost, since a group is only
        // an argument once it closes.
        for input in ["(a b", "(", "a (b (c)"] {
            assert!(parse_args(input).is_err(), "{input:?}");
        }
    }

    #[test]
    fn a_closing_paren_with_no_group_open_is_an_error() {
        for input in [")", "a)", "(a))"] {
            assert!(parse_args(input).is_err(), "{input:?}");
        }
    }
}
