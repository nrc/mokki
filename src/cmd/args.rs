use std::{convert::Infallible, fmt, str::FromStr};

use crate::{InputError, UserError};

/// One argument of a line: what it is, and whether the user has finished
/// typing it.
#[derive(Debug, Clone, PartialEq)]
pub struct ParsedArg {
    pub kind: ParsedArgKind,
    /// Whether anything closes this argument: the whitespace or comma after a
    /// word, the `)` of a group, or the enter which submitted the line.
    ///
    /// False only for the argument at the end of a line which is still being
    /// typed, which is the one a completion finishes rather than follows.
    pub closed: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParsedArgKind {
    /// A single word, number, or quoted string; see [`Atom`].
    Atom(Atom),
    /// A sequence of args delimited by parens.
    Group(Vec<ParsedArg>),
    /// A colon-separated pair: `name: value`; see [`Pair`].
    Pair(Pair),
}

/// A position or an offset in the line, as an argument stores it.
///
/// Saturating rather than wrapping: a line long enough to overflow this is a
/// line nobody typed, and the last character is a better wrong answer than the
/// first.
fn narrow(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// A single word, number, or quoted string: one argument with text in it, as
/// opposed to a group or a pair.
#[derive(Debug, Clone, PartialEq)]
pub struct Atom {
    /// The text, with the quotes around a quoted one left off.
    pub text: String,
    /// Whether it was quoted, which is the only thing left of the quotes:
    /// `'level'` is a string where `level` is the name of a column.
    pub quoted: bool,
    /// Where the text starts in the line it was typed in, counted in
    /// characters rather than bytes so that it lines up with the columns the
    /// line is drawn in. An opening quote is not part of it, for the same
    /// reason it is not part of `text`.
    ///
    /// `u32` rather than `usize` to keep the argument small -- there is one of
    /// these per word of every line parsed -- and a line too long to count in
    /// one is a line nobody typed.
    pub position: u32,
}

/// A colon-separated pair: `name: value`.
///
/// Kept as the one string the user typed rather than as two: the name, the
/// colon and whatever space was left around it, and the value. The two
/// offsets are where the name ends and where the value starts, so the
/// separator between them is whatever was written there.
///
/// A quoted value keeps its text and not its quotes, as a quoted [`Atom`]
/// does, so the text is what was typed apart from those.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    text: String,
    /// Byte offsets into `text`, not character positions: this is sliced
    /// rather than pointed at.
    name_end: u32,
    value_start: u32,
}

impl Pair {
    /// A pair whose name has been read and whose separator is about to be.
    fn new(name: String) -> Pair {
        let end = narrow(name.len());
        Pair {
            text: name,
            name_end: end,
            value_start: end,
        }
    }

    /// Take a character which separates the name from the value: the colon,
    /// or space around it. The value starts after the last of them.
    fn push_separator(&mut self, c: char) {
        self.text.push(c);
        self.value_start = narrow(self.text.len());
    }

    /// Take a character of the value.
    fn push_value(&mut self, c: char) {
        self.text.push(c);
    }

    /// The name, without the colon which follows it.
    pub fn name(&self) -> &str {
        &self.text[..self.name_end as usize]
    }

    /// The value, without the separator in front of it, and without the
    /// quotes if it was quoted.
    pub fn value(&self) -> &str {
        &self.text[self.value_start as usize..]
    }
}

impl ParsedArgKind {
    /// An atom argument, which is what most of them are.
    fn atom(text: String, quoted: bool, position: u32) -> ParsedArgKind {
        ParsedArgKind::Atom(Atom {
            text,
            quoted,
            position,
        })
    }
}

impl ParsedArg {
    /// The whole of a line after a command's shorthand character, as one atom.
    ///
    /// Quoted, though no quotes were typed: the character stands for them, so
    /// the text is kept exactly as it is rather than read as arguments; see
    /// [`Shorthand::SingleQuotedArg`](crate::cmd::Shorthand::SingleQuotedArg).
    ///
    /// Open, as the last argument of a line still being typed is -- `parse`
    /// closes it, as it closes the last argument of any line.
    pub(crate) fn shorthand_atom(text: &str, position: usize) -> ParsedArg {
        ParsedArg {
            kind: ParsedArgKind::atom(text.to_owned(), true, narrow(position)),
            closed: false,
        }
    }

    /// An argument which the line goes on past, as every argument but the last
    /// one of a half-typed line does.
    pub(crate) fn closed(kind: ParsedArgKind) -> ParsedArg {
        ParsedArg { kind, closed: true }
    }

    /// Where the argument was typed, as `(position, length)`, or `None` for an
    /// argument which does not know.
    ///
    /// Only an atom carries a position, so an error about a group or a pair
    /// has nothing in the line to point at.
    pub(crate) fn span(&self) -> Option<(usize, usize)> {
        match &self.kind {
            // The quotes around a quoted atom are left out of the length, as
            // the opening one is already left out of the position: what is
            // pointed at is the text, which is what the error is about.
            //
            // At least one character wide, since a caret of no width points at
            // nothing at all -- `''` is an atom of no text, and an error about
            // it still has to be shown somewhere.
            ParsedArgKind::Atom(a) => Some((a.position as usize, a.text.chars().count().max(1))),
            ParsedArgKind::Group(_) | ParsedArgKind::Pair(..) => None,
        }
    }

    /// An error about this argument, pointed at where the argument was typed
    /// if it is one which knows.
    pub(crate) fn error(&self, message: String) -> UserError {
        match self.span() {
            Some((position, length)) => InputError::new(position, length, message).into(),
            None => UserError::Other(message),
        }
    }
}

/// Whether the argument is closed is about the line rather than about the
/// argument, so it is left out here: two arguments which read the same print
/// the same.
impl fmt::Display for ParsedArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.kind.fmt(f)
    }
}

impl fmt::Display for ParsedArgKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParsedArgKind::Atom(a) => write!(f, "atomic argument: `{}`", a.text),
            ParsedArgKind::Group(args) => {
                f.write_str("grouped argument: `(")?;
                for (i, a) in args.iter().enumerate() {
                    if i != 0 {
                        f.write_str(", ")?;
                    }
                    a.fmt(f)?;
                }
                f.write_str(")`")
            }
            ParsedArgKind::Pair(p) => write!(f, "named argument: `{}: {}`", p.name(), p.value()),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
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

/// Move every atom along by `offset`.
///
/// [`parse_args`] counts from the start of the text it is given, which is the
/// arguments alone; a position is only useful pointing into the whole line the
/// user typed, so whoever cut the arguments out of that line puts back what it
/// removed.
pub(crate) fn shift_positions(args: Vec<ParsedArg>, offset: usize) -> Vec<ParsedArg> {
    args.into_iter()
        .map(|a| ParsedArg {
            kind: match a.kind {
                ParsedArgKind::Atom(a) => {
                    ParsedArgKind::atom(a.text, a.quoted, a.position.saturating_add(narrow(offset)))
                }
                ParsedArgKind::Group(g) => ParsedArgKind::Group(shift_positions(g, offset)),
                // A pair carries no position to move.
                p @ ParsedArgKind::Pair(..) => p,
            },
            ..a
        })
        .collect()
}

/// The arguments of a line.
///
/// Only the arguments: whoever needs to know where each of them was typed
/// wants [`parse_args_and_positions`] instead.
#[cfg(test)]
pub fn parse_args(input: &str) -> Result<Vec<ParsedArg>, UserError> {
    Ok(parse_args_and_positions(input)?.0)
}

/// The arguments of a line, and where each of the outermost ones started, as a
/// character offset into `input` the way an atom's own position is.
///
/// Only the outermost arguments are counted -- one position per argument in
/// the list which comes back -- since what these are for is rewriting one
/// argument of the line, and an argument inside a group is not one the line
/// can be cut at.
///
/// The position is where the argument was typed rather than where its text
/// begins, so a quoted atom starts at its quote and a group at its `(`: what
/// replaces the argument has to replace all of it.
pub(super) fn parse_args_and_positions(
    input: &str,
) -> Result<(Vec<ParsedArg>, Vec<usize>), UserError> {
    let mut result = Vec::new();
    // One entry per argument in `result`, pushed with it.
    let mut positions = Vec::new();
    let mut state_stack = Vec::new();
    let mut state = None;
    let mut quoted = None;
    // Where the things which have to be closed were opened. An error about
    // something left unfinished points at where it began, which is by then
    // well behind the character being read, so each of these is remembered as
    // it is opened: the quote in `quote_pos`, the `:` of a pair in `pair_pos`,
    // and every open paren in `paren_stack`, which is `state_stack` with the
    // positions the groups on it started at.
    let mut quote_pos = 0;
    let mut pair_pos = 0;
    let mut paren_stack: Vec<usize> = Vec::new();
    // The position one past the last character, for spans which run to the end
    // of the arguments.
    let end = input.chars().count();

    // Whether the character being read closes what it ends. Everything the
    // user typed does; the only one which does not is the space added after
    // the input to finish whatever was still being typed, which is how the
    // last argument of a half-typed line comes back open.
    let mut closes;

    // Every argument is pushed by the character which ends it, so that
    // character is what says whether the argument is closed -- every one of
    // them does, except the space this parser adds after the end of the input
    // to finish whatever was still being typed.
    macro_rules! push {
        (pair $p:ident) => {
            let arg = ParsedArg {
                kind: ParsedArgKind::Pair($p),
                closed: closes,
            };
            match state_stack.last_mut() {
                Some(ParsedArgKind::Group(v)) => v.push(arg),
                None => {
                    // A pair is typed from its name, which is where the `:`
                    // was remembered from.
                    positions.push(pair_pos as usize);
                    result.push(arg);
                }
                _ => unreachable!(),
            }
        };
        ($s:ident, $q:expr, $p:expr) => {
            let arg = ParsedArg {
                kind: ParsedArgKind::atom($s, $q, $p),
                closed: closes,
            };
            match state_stack.last_mut() {
                Some(ParsedArgKind::Group(v)) => v.push(arg),
                None => {
                    // An atom's own position leaves the opening quote out;
                    // the quote was typed, so it is part of the argument for
                    // anything which means to replace the whole of it.
                    positions.push(if $q { $p - 1 } else { $p } as usize);
                    result.push(arg);
                }
                _ => unreachable!(),
            }
        };
        () => {
            // A group is only popped by its `)`, so it is closed by the same
            // character which ends it.
            let g = ParsedArg::closed(state_stack.pop().unwrap());
            // In lockstep with `state_stack`, so a group being popped here
            // has its open paren waiting there.
            let open = paren_stack.pop().unwrap();
            match state_stack.last_mut() {
                Some(ParsedArgKind::Group(v)) => v.push(g),
                None => {
                    positions.push(open);
                    result.push(g);
                }
                _ => unreachable!(),
            }
        };
    }

    for (i, c) in input.chars().chain([' ']).enumerate() {
        closes = i < end;
        match state {
            None => match c {
                c if c.is_alphanumeric() => {
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                '+' | '-' => {
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if is_symbol(c) => {
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                '(' => {
                    state_stack.push(ParsedArgKind::Group(Vec::new()));
                    paren_stack.push(i);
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
                    state = Some(ParsedArgKind::atom(String::new(), true, narrow(i + 1)));
                    quoted = Some(c);
                    quote_pos = i;
                }
                _ => {
                    return Err(InputError::new(
                        i,
                        1,
                        format!("Unexpected character in arguments: `{c}`"),
                    )
                    .into());
                }
            },
            Some(ParsedArgKind::Atom(Atom {
                text: mut s,
                quoted: was_quoted,
                position: pos,
            })) => match c {
                '\'' | '"' => match quoted {
                    None => {
                        push!(s, was_quoted, pos);
                        state = Some(ParsedArgKind::atom(String::new(), true, narrow(i + 1)));
                        quoted = Some(c);
                        quote_pos = i;
                    }
                    Some(q @ '\'' | q @ '"') => {
                        if c == q {
                            push!(s, was_quoted, pos);
                            quoted = None;
                            state = None;
                        } else {
                            s.push(c);
                            state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                        }
                    }
                    _ => unreachable!(),
                },
                c if quoted.is_some() => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                ':' => {
                    pair_pos = pos;
                    let mut p = Pair::new(s);
                    p.push_separator(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                '(' => {
                    push!(s, was_quoted, pos);
                    state_stack.push(ParsedArgKind::Group(Vec::new()));
                    paren_stack.push(i);
                    state = None;
                }
                ')' if !state_stack.is_empty() => {
                    push!(s, was_quoted, pos);
                    push!();
                    state = None;
                }
                // An atom is a run of one kind of character, so its last one
                // says which kind it is, and the first character of the other
                // kind ends it. Whitespace between the two is allowed, not
                // needed.
                c if is_symbol(c) && !s.ends_with(is_symbol) => {
                    push!(s, was_quoted, pos);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                // A sign begins a word here for the reason it begins one at
                // the start of an argument: `time>-1` is `time`, `>`, `-1`.
                c if s.ends_with(is_symbol) && (c.is_alphanumeric() || c == '+' || c == '-') => {
                    push!(s, was_quoted, pos);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if is_symbol(c) => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                c if c.is_alphanumeric() => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                // `.` carries on a word -- a number, a version, a dotted name
                // -- but it starts neither a word nor a run of symbols, so
                // after one it is as unexpected as it is at the start of an
                // argument.
                '.' if !s.ends_with(is_symbol) => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                c if c.is_whitespace() || c == ',' => {
                    push!(s, was_quoted, pos);
                    state = None;
                }
                _ => {
                    return Err(InputError::new(
                        i,
                        1,
                        format!("Unexpected character in arguments: `{c}`"),
                    )
                    .into());
                }
            },
            Some(ParsedArgKind::Group(_)) => unreachable!(),
            Some(ParsedArgKind::Pair(mut p)) => match c {
                '\'' | '"' => match quoted {
                    None => {
                        if p.value().is_empty() {
                            quoted = Some(c);
                            quote_pos = i;
                            state = Some(ParsedArgKind::Pair(p));
                        } else {
                            push!(pair p);
                            state = Some(ParsedArgKind::atom(String::new(), true, narrow(i + 1)));
                            quoted = Some(c);
                            quote_pos = i;
                        }
                    }
                    Some(q @ '\'' | q @ '"') => {
                        if c == q {
                            push!(pair p);
                            quoted = None;
                            state = None;
                        } else {
                            p.push_value(c);
                            state = Some(ParsedArgKind::Pair(p));
                        }
                    }
                    _ => unreachable!(),
                },
                c if quoted.is_some() => {
                    p.push_value(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                // The value is one atom, and a run of symbols is one atom,
                // so `n: >=` is a pair -- but the word after that run is the
                // next argument rather than more of the value.
                c if is_symbol(c) && (p.value().is_empty() || p.value().ends_with(is_symbol)) => {
                    p.push_value(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                c if is_symbol(c) => {
                    push!(pair p);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if p.value().ends_with(is_symbol)
                    && (c.is_alphanumeric() || c == '+' || c == '-') =>
                {
                    push!(pair p);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if c.is_alphanumeric() => {
                    p.push_value(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                '.' if !p.value().ends_with(is_symbol) => {
                    p.push_value(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                '(' => {
                    if p.value().is_empty() {
                        return Err(InputError::new(
                            i,
                            1,
                            "Expected an atom (quoted or unquoted) after `:`, found `(`".to_owned(),
                        )
                        .into());
                    } else {
                        push!(pair p);
                        state_stack.push(ParsedArgKind::Group(Vec::new()));
                        paren_stack.push(i);
                        state = None;
                    }
                }
                ')' if !state_stack.is_empty() && !p.value().is_empty() => {
                    push!(pair p);
                    push!();
                    state = None;
                }
                c if c.is_whitespace() || c == ',' => {
                    if p.value().is_empty() {
                        // Space between the colon and the value is part of
                        // the separator rather than part of either side.
                        p.push_separator(c);
                        state = Some(ParsedArgKind::Pair(p));
                    } else {
                        push!(pair p);
                        state = None;
                    }
                }
                _ => {
                    return Err(InputError::new(
                        i,
                        1,
                        format!("Unexpected character in arguments: `{c}`"),
                    )
                    .into());
                }
            },
        }
    }

    // Each of these points at the span from what was left open to the end of
    // what was typed, since that whole span is what the missing character would
    // have closed.
    if let Some(ParsedArgKind::Pair(..)) = state {
        return Err(InputError::new(
            pair_pos as usize,
            end - pair_pos as usize,
            "Expected an atom (quoted or unquoted) after `:`, found end of arguments".to_owned(),
        )
        .into());
    }
    if quoted.is_some() {
        return Err(InputError::new(
            quote_pos,
            end - quote_pos,
            "Unclosed quote in arguments".to_owned(),
        )
        .into());
    }
    // The outermost paren still open, rather than the innermost: it is the one
    // whose group runs to the end of the line, so the span covers every group
    // which was left unclosed.
    if let Some(&open) = paren_stack.first() {
        // The groups which were left open, nested back inside one another as
        // they were typed: everything which did parse is in there, and an
        // unclosed group is exactly the case where completion has something
        // to offer, so it is carried on the error rather than thrown away.
        // None of them are closed: the `)` which would have closed each one
        // is the character the user has not typed.
        let mut group = ParsedArg {
            kind: state_stack
                .pop()
                .expect("a paren on the stack opened a group"),
            closed: false,
        };
        while let Some(outer) = state_stack.pop() {
            let ParsedArgKind::Group(mut v) = outer else {
                unreachable!("only groups are stacked")
            };
            v.push(group);
            group = ParsedArg {
                kind: ParsedArgKind::Group(v),
                closed: false,
            };
        }
        return Err(UserError::UnclosedParen(
            InputError::new(
                open,
                end - open,
                "Unclosed parentheses in arguments".to_owned(),
            ),
            group,
        ));
    }

    Ok((result, positions))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a line's arguments parse to, for the lines which are meant to
    /// parse at all.
    ///
    /// Atom positions are flattened to zero here, and every argument is
    /// closed: these tests are about what the text parses to, and spelling out
    /// the offset of every atom in every expectation would bury that.
    /// `an_atom_knows_where_it_started` and
    /// `an_argument_is_closed_by_whatever_ends_it` use `parse_args` directly
    /// to test the two of them.
    fn args(input: &str) -> Vec<ParsedArg> {
        normalized(parse_args(input).unwrap_or_else(|e| panic!("`{input}` did not parse: {e}")))
    }

    fn normalized(args: Vec<ParsedArg>) -> Vec<ParsedArg> {
        args.into_iter()
            .map(|a| ParsedArg {
                kind: match a.kind {
                    ParsedArgKind::Atom(a) => ParsedArgKind::atom(a.text, a.quoted, 0),
                    ParsedArgKind::Group(g) => ParsedArgKind::Group(normalized(g)),
                    p @ ParsedArgKind::Pair(..) => p,
                },
                closed: true,
            })
            .collect()
    }

    /// One argument normalized, as [`normalized`] does a whole line's worth.
    fn forget(arg: ParsedArg) -> ParsedArg {
        normalized(vec![arg]).pop().unwrap()
    }

    fn atom(s: &str) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::atom(s.to_owned(), false, 0))
    }

    /// The same atom, written with quotes around it.
    fn quoted(s: &str) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::atom(s.to_owned(), true, 0))
    }

    /// A pair, written as it was typed: name, colon, whatever space was left
    /// around it, and value. A quoted value is written without its quotes,
    /// since those are not kept.
    fn pair(text: &str) -> ParsedArg {
        let colon = text.find(':').expect("a pair is written with a colon");
        let after = &text[colon + 1..];
        let value_start = text.len() - after.trim_start().len();

        ParsedArg::closed(ParsedArgKind::Pair(Pair {
            text: text.to_owned(),
            name_end: narrow(colon),
            value_start: narrow(value_start),
        }))
    }

    fn group(args: Vec<ParsedArg>) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::Group(args))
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
    fn the_last_argument_is_kept() {
        // A typed line ends after its last word rather than after a space, so
        // the argument still being built when the input runs out is the usual
        // case, not an edge one.
        assert_eq!(args("one"), [atom("one")]);
        assert_eq!(args("a b"), [atom("a"), atom("b")]);
        assert_eq!(args("n: v"), [pair("n: v")]);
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
            assert!(
                error.to_string().contains("Unexpected character"),
                "{error}"
            );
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
    fn an_argument_is_closed_by_whatever_ends_it() {
        /// Whether each of a line's arguments is closed, groups left whole.
        fn closed(input: &str) -> Vec<bool> {
            parse_args(input)
                .unwrap_or_else(|e| panic!("`{input}` did not parse: {e}"))
                .iter()
                .map(|a| a.closed)
                .collect()
        }

        // The last argument of a line is the one still being typed, and
        // nothing in the line has ended it yet.
        assert_eq!(closed("a b"), [true, false]);
        // Whitespace or a comma after it closes it, and so do the parens of a
        // group starting right after it.
        assert_eq!(closed("a b "), [true, true]);
        assert_eq!(closed("a,b,"), [true, true]);
        assert_eq!(closed("a()"), [true, true]);
        // A quoted atom is closed by its closing quote: `'a'b` is two
        // arguments, so the quote ends the first as much as a space would.
        assert_eq!(closed("'a'"), [true]);
        assert_eq!(closed("n: v"), [false]);
        assert_eq!(closed("n: v "), [true]);

        // A group is closed by its `)`, and so is the last argument inside it.
        let args = parse_args("(a b)").unwrap();
        assert!(args[0].closed);
        let ParsedArgKind::Group(inner) = &args[0].kind else {
            panic!("`(a b)` is a group");
        };
        assert_eq!(
            inner.iter().map(|a| a.closed).collect::<Vec<_>>(),
            [true, true]
        );
    }

    #[test]
    fn a_group_left_open_is_open_and_so_is_every_group_around_it() {
        // The `)` which would have closed each of them is the character the
        // user has not typed, which is what makes the group the one being
        // completed.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("(a (b") else {
            panic!("`(a (b` leaves two groups open");
        };
        assert!(!arg.closed);
        let ParsedArgKind::Group(inner) = &arg.kind else {
            panic!("an open group is still a group");
        };
        // The name in front of the inner group is closed by its `(`, and the
        // one inside it is not closed at all.
        assert!(inner[0].closed);
        assert!(!inner[1].closed);
    }

    #[test]
    fn an_atom_knows_where_it_started() {
        /// Every atom in a line, as `(text, position)`, groups flattened.
        fn positions(input: &str) -> Vec<(String, usize)> {
            fn walk(args: &[ParsedArg], out: &mut Vec<(String, usize)>) {
                for a in args {
                    match &a.kind {
                        ParsedArgKind::Atom(a) => out.push((a.text.clone(), a.position as usize)),
                        ParsedArgKind::Group(g) => walk(g, out),
                        ParsedArgKind::Pair(..) => {}
                    }
                }
            }

            let mut out = Vec::new();
            walk(&parse_args(input).unwrap(), &mut out);
            out
        }

        assert_eq!(positions("a"), [("a".to_owned(), 0)]);
        assert_eq!(
            positions("  a  bc"),
            [("a".to_owned(), 2), ("bc".to_owned(), 5)]
        );
        // A run of symbols is its own atom, and starts where the run does
        // even with no whitespace to separate it from the word before it.
        assert_eq!(
            positions("a>=b"),
            [
                ("a".to_owned(), 0),
                (">=".to_owned(), 1),
                ("b".to_owned(), 3)
            ]
        );
        // The quotes are not part of the atom, so neither is the position of
        // the opening one: `x` starts one character further in.
        assert_eq!(positions("'x'"), [("x".to_owned(), 1)]);
        assert_eq!(
            positions("a 'x y'"),
            [("a".to_owned(), 0), ("x y".to_owned(), 3)]
        );
        // Grouping is not written on the atoms, so the parens count towards
        // the offsets like any other character.
        assert_eq!(
            positions("(a b)"),
            [("a".to_owned(), 1), ("b".to_owned(), 3)]
        );
        // Positions count characters, not bytes, so that they can index the
        // line the way a cursor moves through it.
        assert_eq!(positions("é a"), [("é".to_owned(), 0), ("a".to_owned(), 2)]);
    }

    /// The span an error points at, as `(position, length)`.
    fn error_span(input: &str) -> (usize, usize) {
        match parse_args(input) {
            Ok(args) => panic!("`{input}` parsed: {args:?}"),
            Err(UserError::InputError(e) | UserError::UnclosedParen(e, _)) => e.span(),
            Err(e) => panic!("`{input}` was not reported against the line: {e}"),
        }
    }

    #[test]
    fn an_unexpected_character_is_pointed_at() {
        // One character wide: the rest of the line is fine, and widening the
        // span would say otherwise.
        assert_eq!(error_span("a;b"), (1, 1));
        assert_eq!(error_span("  a_b"), (3, 1));
        assert_eq!(error_span(".5"), (0, 1));
        assert_eq!(error_span(")"), (0, 1));
        // Which character is wrong depends on what came before it, so the
        // position is the one being read rather than the start of the atom.
        assert_eq!(error_span("n: >.5"), (4, 1));
        assert_eq!(error_span("n: (v)"), (3, 1));
    }

    #[test]
    fn something_left_open_is_pointed_at_from_where_it_was_opened() {
        // The character which would have closed it was never typed, so there
        // is nothing to point at at the end of the line; what the user has to
        // look at is the quote or paren which is still waiting, and the span
        // runs from there to the end to show how much it swallowed.
        assert_eq!(error_span("'abc"), (0, 4));
        assert_eq!(error_span("a 'x"), (2, 2));
        assert_eq!(error_span("(a b"), (0, 4));
        // The outermost unclosed paren, so that the span covers every group
        // which was left open rather than only the innermost.
        assert_eq!(error_span("a (b (c)"), (2, 6));
        // A pair is opened by its `:` but pointed at from its name, which is
        // the part the user would have to read to see what has no value.
        assert_eq!(error_span("n:"), (0, 2));
        assert_eq!(error_span("a n: "), (2, 3));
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
        assert_eq!(args("n: v"), [pair("n: v")]);
        assert_eq!(args("n:v"), [pair("n:v")]);
    }

    #[test]
    fn a_pair_value_may_be_quoted() {
        assert_eq!(args("n: 'a b'"), [pair("n: a b")]);
        assert_eq!(args("n:'a b'"), [pair("n:a b")]);
    }

    #[test]
    fn a_pair_reads_back_the_two_sides_of_its_text() {
        // The text is the argument as it was typed, so whatever was written
        // between the two sides is in it and in neither of them -- however
        // much of it there was.
        let ParsedArgKind::Pair(p) = &args("n:   v")[0].kind else {
            panic!("`n:   v` is a pair");
        };
        assert_eq!(p.name(), "n");
        assert_eq!(p.value(), "v");
        assert_eq!(p.text, "n:   v");

        // A quoted value keeps its text and not its quotes, so the text is
        // what was typed apart from those.
        let ParsedArgKind::Pair(p) = &args("n: 'a b'")[0].kind else {
            panic!("`n: 'a b'` is a pair");
        };
        assert_eq!(p.value(), "a b");
        assert_eq!(p.text, "n: a b");
    }

    #[test]
    fn a_pair_ends_at_its_value() {
        // The word after the value is an argument of its own, not more value.
        assert_eq!(args("n: v w"), [pair("n: v"), atom("w")]);
        assert_eq!(args("a n: v b"), [atom("a"), pair("n: v"), atom("b")]);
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
            assert!(
                error.to_string().contains("Unexpected character"),
                "{error}"
            );
        }
    }

    #[test]
    fn a_pair_value_may_be_a_run_of_symbols() {
        // A value is one atom, and the run is one atom.
        assert_eq!(args("n: >="), [pair("n: >=")]);
        assert_eq!(args("n:>="), [pair("n:>=")]);
        // And it ends where the next argument starts, with or without the
        // whitespace which would have separated them.
        assert_eq!(args("n:>=2"), [pair("n:>="), atom("2")]);
        assert_eq!(args("n:v>=2"), [pair("n:v"), atom(">="), atom("2")]);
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
            [group(vec![pair("n: v"), quoted("a b")])]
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
    fn an_unclosed_group_carries_what_was_typed_inside_it() {
        // The arguments are only wanted for completing the group, so an error
        // which threw them away would leave nothing to complete against.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("(a b") else {
            panic!("`(a b` leaves a group open");
        };
        assert_eq!(forget(arg), group(vec![atom("a"), atom("b")]));

        // Nested groups come back nested, outermost first, since that is the
        // one the span points at.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("(a (b") else {
            panic!("`(a (b` leaves two groups open");
        };
        assert_eq!(forget(arg), group(vec![atom("a"), group(vec![atom("b")])]));

        // A group with nothing in it yet is still the group which was opened.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("(") else {
            panic!("`(` leaves a group open");
        };
        assert_eq!(forget(arg), group(vec![]));
    }

    #[test]
    fn a_closing_paren_with_no_group_open_is_an_error() {
        for input in [")", "a)", "(a))"] {
            assert!(parse_args(input).is_err(), "{input:?}");
        }
    }
}
