use std::fmt;

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedArg {
    /// A single word, number, or quoted string.
    Atom(String),
    /// A sequence of args delimited by parens.
    Group(Vec<ParsedArg>),
    /// A colon-separated pair: `name: value`.
    Pair(String, String),
}

impl fmt::Display for ParsedArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParsedArg::Atom(s) => write!(f, "atomic argument: `{s}`"),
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
        ($s:ident) => {
            match state_stack.last_mut() {
                Some(ParsedArg::Group(v)) => v.push(ParsedArg::Atom($s)),
                None => result.push(ParsedArg::Atom($s)),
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
                    state = Some(ParsedArg::Atom(c.to_string()));
                }
                '+' | '-' => {
                    state = Some(ParsedArg::Atom(c.to_string()));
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
                    state = Some(ParsedArg::Atom(String::new()));
                    quoted = Some(c);
                }
                _ => {
                    return Err(format!(
                        "Unexpected character in arguments: `{c}` (found: {result:?}, {state:?})"
                    ));
                }
            },
            Some(ParsedArg::Atom(mut s)) => match c {
                '\'' | '"' => match quoted {
                    None => {
                        push!(s);
                        state = Some(ParsedArg::Atom(String::new()));
                        quoted = Some(c);
                    }
                    Some(q @ '\'' | q @ '"') => {
                        if c == q {
                            push!(s);
                            quoted = None;
                            state = None;
                        } else {
                            s.push(c);
                            state = Some(ParsedArg::Atom(s));
                        }
                    }
                    _ => unreachable!(),
                },
                c if quoted.is_some() => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s));
                }
                ':' => {
                    state = Some(ParsedArg::Pair(s, String::new()));
                }
                '(' => {
                    push!(s);
                    state_stack.push(ParsedArg::Group(Vec::new()));
                    state = None;
                }
                ')' if !state_stack.is_empty() => {
                    push!(s);
                    push!();
                    state = None;
                }
                c if c.is_alphanumeric() => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s));
                }
                '.' => {
                    s.push(c);
                    state = Some(ParsedArg::Atom(s));
                }
                c if c.is_whitespace() || c == ',' => {
                    push!(s);
                    state = None;
                }
                _ => {
                    return Err(format!(
                        "Unexpected character in arguments: `{c}` (found: {result:?}, {:?})",
                        ParsedArg::Atom(s)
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
                            state = Some(ParsedArg::Atom(String::new()));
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
                c if c.is_alphanumeric() => {
                    s.push(c);
                    state = Some(ParsedArg::Pair(n, s));
                }
                '.' => {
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
        ParsedArg::Atom(s.to_owned())
    }

    fn pair(name: &str, value: &str) -> ParsedArg {
        ParsedArg::Pair(name.to_owned(), value.to_owned())
    }

    fn group(args: Vec<ParsedArg>) -> ParsedArg {
        ParsedArg::Group(args)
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
    fn a_character_an_atom_cannot_hold_is_reported_with_the_character() {
        // Only alphanumerics and `.` make a bare atom, so everything else has
        // to be quoted -- the `_` and `-` of field names and flags included.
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
        assert_eq!(args("'a b'"), [atom("a b")]);
        assert_eq!(args("\"a b\""), [atom("a b")]);
        assert_eq!(args("'say \"hi\"'"), [atom("say \"hi\"")]);
        assert_eq!(args("\"it's\""), [atom("it's")]);
    }

    #[test]
    fn a_quoted_atom_may_hold_what_a_bare_one_cannot() {
        // Which is what quoting is for: a path, a message, a filter.
        assert_eq!(args("'src/main.rs'"), [atom("src/main.rs")]);
        assert_eq!(args("'a: b, c'"), [atom("a: b, c")]);
    }

    #[test]
    fn an_empty_quoted_string_is_an_atom() {
        // An empty value is still a value; dropping it would hand the command
        // fewer arguments than were typed.
        assert_eq!(args("'' x"), [atom(""), atom("x")]);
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
            [group(vec![pair("n", "v"), atom("a b")])]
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
