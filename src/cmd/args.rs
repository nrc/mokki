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
    /// An atom and the parenthesised group which follows it: `span(name)`.
    ///
    /// Touching is what makes one: `f(x)` is a call, and `f (x)` is the atom
    /// and the group it was before there were calls. A run of symbols is no
    /// name either, so `!(level)` is still `!` applied to a group.
    Call(Atom, Vec<ParsedArg>),
    /// Words joined by `::`: `app::db::pool`; see [`Path`].
    Path(Path),
}

/// A position or an offset in the line, as an argument or an error stores it.
///
/// Saturating rather than wrapping: a line long enough to overflow this is a
/// line nobody typed, and the last character is a better wrong answer than the
/// first.
pub(crate) fn narrow(index: usize) -> u32 {
    u32::try_from(index).unwrap_or(u32::MAX)
}

/// The same for an [`Atom::width`], which is narrower again.
fn narrow_width(width: u32) -> u16 {
    u16::try_from(width).unwrap_or(u16::MAX)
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
    /// How many characters of the line the text took, counted from
    /// [`position`](Self::position).
    ///
    /// Not the length of the text: an escape is two characters of line and
    /// one of text, so `'a\nb'` is four characters wide and three long. The
    /// quotes are outside it, as the opening one is outside `position`.
    ///
    /// Kept rather than worked out, because the text no longer says: once the
    /// escapes have been read there is nothing left to count them by, and the
    /// carets under an error have to cover what the user typed.
    ///
    /// On the name of a [`Call`](ParsedArgKind::Call) this runs to the `)`
    /// rather than to the end of the name: the whole call is the one
    /// argument, and nothing reads the name's own width.
    ///
    /// `u16` rather than `u32`, which keeps an [`Atom`] the size it was
    /// before this was added to it: a `position` has to reach anywhere in the
    /// line, but a single argument that wide is one nobody typed.
    pub width: u16,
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

/// Words joined by `::`, typed without quotes: `app::db::pool`.
///
/// A module path is what a target is, and quoting one to get it past the `:`
/// of a pair is a chore; `::` is never the start of a pair's value, so it is
/// free to mean this instead.
#[derive(Debug, Clone, PartialEq)]
pub struct Path {
    /// One atom per word, each where it was typed, and none of them quoted.
    ///
    /// The last is empty in a path which ends on `::`, which only the end of
    /// the arguments can leave: that is a path still being typed, and a prefix
    /// of the ones it could be finished as.
    pub segments: Vec<Atom>,
}

impl Path {
    /// The path as it was typed: the words and the `::` between them.
    pub fn text(&self) -> String {
        self.segments
            .iter()
            .map(|a| a.text.as_str())
            .collect::<Vec<_>>()
            .join("::")
    }
}

impl ParsedArgKind {
    /// An atom argument, which is what most of them are.
    ///
    /// As wide in the line as its text is long, which is right for text with
    /// no escapes in it: the parser sets the real width as it pushes the
    /// argument, since only it knows where the text ended.
    fn atom(text: String, quoted: bool, position: u32) -> ParsedArgKind {
        let width = narrow_width(narrow(text.chars().count()));
        ParsedArgKind::Atom(Atom {
            text,
            quoted,
            position,
            width,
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
            // The width rather than the length of the text: an escape is two
            // characters of line and one of text, so a caret run measured off
            // the text would stop short and end in the middle of one.
            //
            // At least one character wide, since a caret of no width points at
            // nothing at all -- `''` is an atom of no text, and an error about
            // it still has to be shown somewhere.
            ParsedArgKind::Atom(a) => Some((a.position as usize, (a.width as usize).max(1))),
            // A call is pointed at by its name, which is what an error about
            // one is about; the arguments point at themselves.
            ParsedArgKind::Call(a, _) => Some((a.position as usize, (a.width as usize).max(1))),
            // From the first word to the end of the last, `::`s and all.
            ParsedArgKind::Path(p) => {
                let (first, last) = (p.segments.first()?, p.segments.last()?);
                let end = last.position as usize + last.width as usize;
                Some((
                    first.position as usize,
                    end.saturating_sub(first.position as usize).max(1),
                ))
            }
            ParsedArgKind::Group(_) | ParsedArgKind::Pair(..) => None,
        }
    }

    /// The text of an unquoted atom, or `None` for any other argument: a
    /// keyword or an operator is only ever typed bare, and quoted, the same
    /// text is a string.
    pub(crate) fn unquoted(&self) -> Option<&str> {
        match &self.kind {
            ParsedArgKind::Atom(a) if !a.quoted => Some(&a.text),
            _ => None,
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

/// Tests look at the atoms of a line wherever they are in it.
#[cfg(test)]
impl ParsedArg {
    /// Every atom in the argument, in the order they were typed: a group's
    /// and a call's arguments, a call's name in front of them, and each word
    /// of a path. A pair holds none.
    pub(crate) fn atoms(&self) -> Vec<&Atom> {
        match &self.kind {
            ParsedArgKind::Atom(a) => vec![a],
            ParsedArgKind::Group(args) => args.iter().flat_map(ParsedArg::atoms).collect(),
            ParsedArgKind::Call(name, args) => std::iter::once(name)
                .chain(args.iter().flat_map(ParsedArg::atoms))
                .collect(),
            ParsedArgKind::Path(p) => p.segments.iter().collect(),
            ParsedArgKind::Pair(..) => Vec::new(),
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
            ParsedArgKind::Atom(a) => write!(f, "atomic argument: `{}`", shown(&a.text)),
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
            ParsedArgKind::Pair(p) => write!(
                f,
                "named argument: `{}: {}`",
                shown(p.name()),
                shown(p.value())
            ),
            ParsedArgKind::Call(atom, args) => {
                write!(f, "call argument: `{}(", shown(&atom.text))?;
                for (i, a) in args.iter().enumerate() {
                    if i != 0 {
                        f.write_str(", ")?;
                    }
                    a.fmt(f)?;
                }
                f.write_str(")`")
            }
            ParsedArgKind::Path(p) => write!(f, "path argument: `{}`", shown(&p.text())),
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
    StartsWith,
    EndsWith,
    /// `<<`: a number within a range.
    Within,
    And,
    Or,
    /// `&=`, which is no operator: it starts a `filter` line, to join what
    /// follows to the filter already set with `&`.
    AndEq,
    /// `|=`, the same as [`Symbol::AndEq`] with `|`.
    OrEq,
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
            Symbol::StartsWith => ">>>",
            Symbol::EndsWith => ">><",
            Symbol::Within => "<<",
            Symbol::And => "&",
            Symbol::Or => "|",
            Symbol::AndEq => "&=",
            Symbol::OrEq => "|=",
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
            ">>>" => Symbol::StartsWith,
            ">><" => Symbol::EndsWith,
            "<<" => Symbol::Within,
            "&" => Symbol::And,
            "|" => Symbol::Or,
            "&=" => Symbol::AndEq,
            "|=" => Symbol::OrEq,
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

/// Whether an atom is one of the two operators a range is written with: `..`,
/// which leaves out the number after it, and `..=`, which takes it in.
///
/// Neither is a [`Symbol`], since `.` is no symbol character: it carries on a
/// number, and a run of symbols ends at the first word character. The lexer
/// reads the two of them as tokens of their own instead.
pub(super) fn is_range(text: &str) -> bool {
    matches!(text, ".." | "..=")
}

/// What a backslash and `c` stand for inside a quoted argument, or `None` for
/// the characters which spell no escape.
///
/// Only inside quotes: a backslash in a bare word is the character it always
/// was, which is to say one the parser turns away. The list is short on
/// purpose -- these are the characters a line cannot otherwise hold, plus the
/// two which would otherwise end the argument.
pub(super) fn unescape(c: char) -> Option<char> {
    Some(match c {
        'n' => '\n',
        't' => '\t',
        'r' => '\r',
        '0' => '\0',
        '\\' => '\\',
        '\'' => '\'',
        '"' => '"',
        _ => return None,
    })
}

/// The character which follows a backslash to write `c` inside an argument
/// quoted with `quote`, or `None` for the characters which stand for
/// themselves.
///
/// The inverse of [`unescape`], for writing a line which could have been
/// typed. The quote which is not in use stands for itself, which is what lets
/// `"it's"` be written without an escape; `None` is for text which is not
/// being quoted at all, where neither kind needs one.
fn escape_char(c: char, quote: Option<char>) -> Option<char> {
    match c {
        '\\' => Some('\\'),
        '\n' => Some('n'),
        '\t' => Some('t'),
        '\r' => Some('r'),
        '\0' => Some('0'),
        c if Some(c) == quote => Some(c),
        _ => None,
    }
}

/// Text as a message can show it: the characters a line cannot hold written
/// as the escapes they were typed as, and everything else left alone.
///
/// Unquoted, since the message puts its own marks around it. What this is for
/// is keeping a newline in an argument from becoming a newline in the message
/// about it -- which would take the carets drawn above it out of line, and
/// put half the sentence somewhere the user is not looking.
pub(crate) fn shown(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    push_escaped(&mut result, text, None);
    result
}

/// Write `text` onto the end of `out`, with a backslash in front of each
/// character which needs one inside `quote`; see [`escape_char`].
pub(super) fn push_escaped(out: &mut String, text: &str, quote: Option<char>) {
    for c in text.chars() {
        match escape_char(c, quote) {
            Some(e) => {
                out.push('\\');
                out.push(e);
            }
            None => out.push(c),
        }
    }
}

/// The characters a word is spelled with. `_` is one of them so that a name
/// with an underscore in it -- `thread_name`, or a field a log line carries
/// -- is one atom rather than an error on the underscore.
pub(super) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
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
                ParsedArgKind::Atom(a) => ParsedArgKind::Atom(Atom {
                    position: a.position.saturating_add(narrow(offset)),
                    ..a
                }),
                ParsedArgKind::Group(g) => ParsedArgKind::Group(shift_positions(g, offset)),
                ParsedArgKind::Call(atom, args) => ParsedArgKind::Call(
                    Atom {
                        position: atom.position.saturating_add(narrow(offset)),
                        ..atom
                    },
                    shift_positions(args, offset),
                ),
                ParsedArgKind::Path(p) => ParsedArgKind::Path(Path {
                    segments: p
                        .segments
                        .into_iter()
                        .map(|a| Atom {
                            position: a.position.saturating_add(narrow(offset)),
                            ..a
                        })
                        .collect(),
                }),
                // A pair carries no position to move.
                p @ ParsedArgKind::Pair(..) => p,
            },
            ..a
        })
        .collect()
}

/// A group whose `)` has not been read yet.
struct OpenGroup {
    /// Where the argument it will become starts, which is what an error
    /// about it being left open points from: the `(`, or the name of a call.
    at: usize,
    /// The atom the `(` touched, for a group which is a call.
    callee: Option<Atom>,
    /// The arguments read inside it so far.
    args: Vec<ParsedArg>,
}

impl OpenGroup {
    /// The finished group, as whichever of the two things its `(` opened: a
    /// call when an atom was touching it, and a group on its own when nothing
    /// was. `end` is one past the last character of it.
    fn close(self, end: usize) -> ParsedArgKind {
        match self.callee {
            Some(atom) => {
                // The whole call is what an error about it points at, so the
                // name's width runs to the end of the call rather than to the
                // end of the name; see `Atom::width`.
                let width = narrow_width(narrow(end).saturating_sub(atom.position));
                ParsedArgKind::Call(Atom { width, ..atom }, self.args)
            }
            None => ParsedArgKind::Group(self.args),
        }
    }
}

/// The error for a character which can go nowhere it has been typed.
fn unexpected(i: usize, c: char) -> UserError {
    InputError::new(i, 1, format!("Unexpected character in arguments: `{c}`")).into()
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
    // The groups whose `)` has not been read yet, innermost last.
    let mut stack: Vec<OpenGroup> = Vec::new();
    let mut state = None;
    let mut quoted = None;
    // Where the things which have to be closed were opened. An error about
    // something left unfinished points at where it began, which is by then
    // well behind the character being read, so each of these is remembered as
    // it is opened: the quote in `quote_pos`, the `:` of a pair in `pair_pos`,
    // and every open paren on `stack`.
    let mut quote_pos = 0;
    let mut pair_pos = 0;
    // Where the backslash of an escape being read was, for the error about an
    // escape which spells nothing -- and `None` the rest of the time, which is
    // what says the character being read is its own.
    let mut escape: Option<usize> = None;
    // The position one past the last character, for spans which run to the end
    // of the arguments.
    let end = input.chars().count();
    // For the one place a character is read before it is reached: whether a
    // `:` is the first half of a `::`.
    let chars: Vec<char> = input.chars().collect();
    // How many of the characters after this one have been read with it, and
    // are passed over: the second `:` of a `::`, and the rest of a `..` or a
    // `..=`.
    let mut skip = 0;

    // Whether the character being read closes what it ends. Everything the
    // user typed does; the only one which does not is the space added after
    // the input to finish whatever was still being typed, which is how the
    // last argument of a half-typed line comes back open.
    let mut closes;
    // The index of the character being read, for the same reason `closes` is
    // here: `push!` is written before the loop, so the loop's own variables
    // are not in scope inside it.
    let mut index;

    // Every argument is pushed by the character which ends it, so that
    // character is what says whether the argument is closed -- every one of
    // them does, except the space this parser adds after the end of the input
    // to finish whatever was still being typed.
    // An argument finished: into the group it is in, or, outside every group,
    // onto the line along with where it was typed.
    macro_rules! emit {
        ($arg:expr, $at:expr) => {
            let arg = $arg;
            match stack.last_mut() {
                Some(open) => open.args.push(arg),
                None => {
                    positions.push($at);
                    result.push(arg);
                }
            }
        };
    }

    macro_rules! push {
        (path $p:ident) => {
            let mut p = $p;
            let first = p.segments[0].position;
            // Only the last word is still open: each of the others was
            // measured as the `::` after it was read.
            let last = p.segments.last_mut().unwrap();
            last.width = narrow_width(narrow(index).saturating_sub(last.position));
            emit!(
                ParsedArg {
                    kind: ParsedArgKind::Path(p),
                    closed: closes,
                },
                first as usize
            );
        };
        (pair $p:ident) => {
            // A pair is typed from its name, which is where the `:` was
            // remembered from.
            emit!(
                ParsedArg {
                    kind: ParsedArgKind::Pair($p),
                    closed: closes,
                },
                pair_pos as usize
            );
        };
        ($s:ident, $q:expr, $p:expr) => {
            // How much of the line the text took: `i` is the character which
            // ends the atom and `$p` is where its text began, so an escape is
            // counted as the two characters it was typed as rather than as
            // the one it stands for.
            let width = narrow_width(narrow(index).saturating_sub($p));
            // An atom's own position leaves the opening quote out; the quote
            // was typed, so it is part of the argument for anything which
            // means to replace the whole of it.
            emit!(
                ParsedArg {
                    kind: ParsedArgKind::Atom(Atom {
                        text: $s,
                        quoted: $q,
                        position: $p,
                        width,
                    }),
                    closed: closes,
                },
                if $q { $p - 1 } else { $p } as usize
            );
        };
        (range) => {
            // Read whole as soon as its first `.` is, since neither `.` nor
            // `..` is anything on its own: `..=` if an `=` follows, and `..`
            // otherwise.
            let width = if chars.get(index + 2) == Some(&'=') {
                3
            } else {
                2
            };
            emit!(
                ParsedArg {
                    kind: ParsedArgKind::Atom(Atom {
                        text: chars[index..index + width].iter().collect(),
                        quoted: false,
                        position: narrow(index),
                        width: narrow_width(narrow(width)),
                    }),
                    closed: index + width < end,
                },
                index
            );
            skip = width - 1;
        };
        () => {
            // A group is only popped by its `)`, so it is closed by the same
            // character which ends it -- and ends one past it.
            let group = stack.pop().expect("a `)` is only read with a group open");
            let at = group.at;
            emit!(ParsedArg::closed(group.close(index + 1)), at);
        };
    }

    for (i, c) in input.chars().chain([' ']).enumerate() {
        closes = i < end;
        index = i;
        if skip > 0 {
            skip -= 1;
            continue;
        }

        // A character behind a backslash is text whatever it would otherwise
        // have been -- the quote which would have closed the argument
        // included -- so it is taken before the states below get a look at it.
        if let Some(at) = escape {
            escape = None;
            // The line ends on the backslash itself: this is the space added
            // after the input rather than anything the user typed, and the
            // unclosed quote which must also be there is the better thing to
            // say about it.
            if !closes {
                continue;
            }
            let Some(c) = unescape(c) else {
                return Err(InputError::new(
                    at,
                    2,
                    format!("Unknown escape in arguments: `\\{c}`"),
                )
                .into());
            };
            // An escape only starts inside a quote, and a quote is only open
            // while one of these two is being read.
            state = match state {
                Some(ParsedArgKind::Atom(mut a)) => {
                    a.text.push(c);
                    Some(ParsedArgKind::Atom(a))
                }
                Some(ParsedArgKind::Pair(mut p)) => {
                    p.push_value(c);
                    Some(ParsedArgKind::Pair(p))
                }
                _ => unreachable!("an escape is only read inside a quoted argument"),
            };
            continue;
        }

        match state {
            None => match c {
                // A word, a sign -- which starts a word -- or a run of symbols.
                c if is_word(c) || is_symbol(c) || c == '+' || c == '-' => {
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                '.' if chars.get(i + 1) == Some(&'.') => {
                    push!(range);
                }
                // A dot and a number: a fraction with no whole part, and the
                // id `fields` gives a group of events with no message. Not
                // straight after the dots of a range, where a third dot is a
                // typo rather than the start of a number.
                '.' if chars.get(i + 1).is_some_and(char::is_ascii_digit)
                    && (i == 0 || chars[i - 1] != '.') =>
                {
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                '(' => {
                    stack.push(OpenGroup {
                        at: i,
                        callee: None,
                        args: Vec::new(),
                    });
                    state = None;
                }
                ')' if !stack.is_empty() => {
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
                    return Err(unexpected(i, c));
                }
            },
            Some(ParsedArgKind::Atom(Atom {
                text: mut s,
                quoted: was_quoted,
                position: pos,
                // Worked out again by `push!` when the atom is finished: how
                // wide it is is not known while it is still being read.
                width: _,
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
                '\\' if quoted.is_some() => {
                    escape = Some(i);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                c if quoted.is_some() => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                // A word and a `::` touching it start a path rather than a
                // pair, which would have nothing to do with the second `:`.
                // Only a word: a sign or a run of symbols names no module.
                ':' if chars.get(i + 1) == Some(&':') && s.starts_with(is_word) => {
                    skip = 1;
                    let first = Atom {
                        width: narrow_width(narrow(i).saturating_sub(pos)),
                        text: s,
                        quoted: false,
                        position: pos,
                    };
                    let next = Atom {
                        text: String::new(),
                        quoted: false,
                        position: narrow(i + 2),
                        width: 0,
                    };
                    state = Some(ParsedArgKind::Path(Path {
                        segments: vec![first, next],
                    }));
                }
                ':' => {
                    pair_pos = pos;
                    let mut p = Pair::new(s);
                    p.push_separator(c);
                    state = Some(ParsedArgKind::Pair(p));
                }
                // An atom the `(` touches names a call rather than ending
                // where the group begins; see [`ParsedArgKind::Call`]. A run
                // of symbols is no name -- `!(level)` is `!` applied to a
                // group -- and an atom is a run of one kind of character, so
                // its last one says which it is.
                '(' if !s.ends_with(is_symbol) => {
                    // The whole call is the argument, so it starts where its
                    // name does: that is the position the line would be cut
                    // at, and the span an unclosed `(` is reported over.
                    stack.push(OpenGroup {
                        at: pos as usize,
                        callee: Some(Atom {
                            // The name ends where the `(` begins, and holds no
                            // escapes: a call is only named by a bare word.
                            width: narrow_width(narrow(i).saturating_sub(pos)),
                            text: s,
                            quoted: was_quoted,
                            position: pos,
                        }),
                        args: Vec::new(),
                    });
                    state = None;
                }
                '(' => {
                    push!(s, was_quoted, pos);
                    stack.push(OpenGroup {
                        at: i,
                        callee: None,
                        args: Vec::new(),
                    });
                    state = None;
                }
                ')' if !stack.is_empty() => {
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
                c if s.ends_with(is_symbol) && (is_word(c) || c == '+' || c == '-') => {
                    push!(s, was_quoted, pos);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if is_symbol(c) => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                c if is_word(c) => {
                    s.push(c);
                    state = Some(ParsedArgKind::atom(s, was_quoted, pos));
                }
                // Two dots end whatever they touch, so `1..5` is the three
                // arguments `1 .. 5` is -- which leaves `..` spelling nothing
                // inside a bare word.
                '.' if chars.get(i + 1) == Some(&'.') => {
                    push!(s, was_quoted, pos);
                    push!(range);
                    state = None;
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
                    return Err(unexpected(i, c));
                }
            },
            Some(ParsedArgKind::Path(mut p)) => {
                let last = p.segments.last_mut().unwrap();
                match c {
                    c if is_word(c) => {
                        last.text.push(c);
                        state = Some(ParsedArgKind::Path(p));
                    }
                    // A word of a path is a word as an atom is: `.` carries
                    // one on but does not start one.
                    '.' if !last.text.is_empty() => {
                        last.text.push(c);
                        state = Some(ParsedArgKind::Path(p));
                    }
                    ':' if !last.text.is_empty() && chars.get(i + 1) == Some(&':') => {
                        skip = 1;
                        last.width = narrow_width(narrow(i).saturating_sub(last.position));
                        p.segments.push(Atom {
                            text: String::new(),
                            quoted: false,
                            position: narrow(i + 2),
                            width: 0,
                        });
                        state = Some(ParsedArgKind::Path(p));
                    }
                    // The end of the arguments, after a `::`: a path still
                    // being typed; see `Path::segments`.
                    _ if last.text.is_empty() && !closes => {
                        push!(path p);
                        state = None;
                    }
                    _ if last.text.is_empty() => {
                        // At the `::`, which is what wants a word after it.
                        return Err(InputError::new(
                            last.position as usize - 2,
                            2,
                            format!("Expected a name after `::`, found `{c}`"),
                        )
                        .into());
                    }
                    c if c.is_whitespace() || c == ',' => {
                        push!(path p);
                        state = None;
                    }
                    c if is_symbol(c) => {
                        push!(path p);
                        state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                    }
                    '\'' | '"' => {
                        push!(path p);
                        state = Some(ParsedArgKind::atom(String::new(), true, narrow(i + 1)));
                        quoted = Some(c);
                        quote_pos = i;
                    }
                    // A path names no call, so the parens which touch it are
                    // a group of their own, as they are after a pair.
                    '(' => {
                        push!(path p);
                        stack.push(OpenGroup {
                            at: i,
                            callee: None,
                            args: Vec::new(),
                        });
                        state = None;
                    }
                    ')' if !stack.is_empty() => {
                        push!(path p);
                        push!();
                        state = None;
                    }
                    _ => {
                        return Err(unexpected(i, c));
                    }
                }
            }
            // Neither is ever what is being read: a group is only ever on
            // the stack, and a call is made out of one as its `)` pops it.
            Some(ParsedArgKind::Group(_) | ParsedArgKind::Call(..)) => unreachable!(),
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
                '\\' if quoted.is_some() => {
                    escape = Some(i);
                    state = Some(ParsedArgKind::Pair(p));
                }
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
                c if p.value().ends_with(is_symbol) && (is_word(c) || c == '+' || c == '-') => {
                    push!(pair p);
                    state = Some(ParsedArgKind::atom(c.to_string(), false, narrow(i)));
                }
                c if is_word(c) => {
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
                        stack.push(OpenGroup {
                            at: i,
                            callee: None,
                            args: Vec::new(),
                        });
                        state = None;
                    }
                }
                ')' if !stack.is_empty() && !p.value().is_empty() => {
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
                    return Err(unexpected(i, c));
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
    if let Some(open) = stack.first().map(|group| group.at) {
        // The groups which were left open, nested back inside one another as
        // they were typed: everything which did parse is in there, and an
        // unclosed group is exactly the case where completion has something
        // to offer, so it is carried on the error rather than thrown away.
        // None of them are closed: the `)` which would have closed each one
        // is the character the user has not typed.
        let mut inner: Option<ParsedArg> = None;
        while let Some(mut outer) = stack.pop() {
            outer.args.extend(inner.take());
            inner = Some(ParsedArg {
                // A call left open runs to the end of what was typed, which
                // is the span the unclosed paren is reported over too.
                kind: outer.close(end),
                closed: false,
            });
        }
        let group = inner.expect("a paren on the stack opened a group");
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
    /// Atom positions and widths are flattened to zero here, and every
    /// argument is closed: these tests are about what the text parses to, and
    /// spelling out where every atom sat in the line would bury that.
    /// `an_atom_knows_where_it_started`, `an_atom_knows_how_wide_it_was` and
    /// `an_argument_is_closed_by_whatever_ends_it` use `parse_args` directly
    /// to test those.
    fn args(input: &str) -> Vec<ParsedArg> {
        normalized(parse_args(input).unwrap_or_else(|e| panic!("`{input}` did not parse: {e}")))
    }

    fn normalized(args: Vec<ParsedArg>) -> Vec<ParsedArg> {
        args.into_iter()
            .map(|a| ParsedArg {
                kind: match a.kind {
                    ParsedArgKind::Atom(a) => ParsedArgKind::Atom(flat(a)),
                    ParsedArgKind::Group(g) => ParsedArgKind::Group(normalized(g)),
                    ParsedArgKind::Call(a, args) => ParsedArgKind::Call(flat(a), normalized(args)),
                    ParsedArgKind::Path(p) => ParsedArgKind::Path(Path {
                        segments: p.segments.into_iter().map(flat).collect(),
                    }),
                    p @ ParsedArgKind::Pair(..) => p,
                },
                closed: true,
            })
            .collect()
    }

    /// One atom with its place in the line forgotten.
    fn flat(atom: Atom) -> Atom {
        Atom {
            position: 0,
            width: 0,
            ..atom
        }
    }

    /// One argument normalized, as [`normalized`] does a whole line's worth.
    fn forget(arg: ParsedArg) -> ParsedArg {
        normalized(vec![arg]).pop().unwrap()
    }

    fn atom(s: &str) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::Atom(Atom {
            text: s.to_owned(),
            quoted: false,
            position: 0,
            width: 0,
        }))
    }

    /// The same atom, written with quotes around it.
    fn quoted(s: &str) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::Atom(Atom {
            text: s.to_owned(),
            quoted: true,
            position: 0,
            width: 0,
        }))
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

    /// A call of `name`, with its position flattened the way [`normalized`]
    /// flattens an atom's.
    fn call(name: &str, args: Vec<ParsedArg>) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::Call(
            Atom {
                text: name.to_owned(),
                quoted: false,
                position: 0,
                width: 0,
            },
            args,
        ))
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
            Symbol::StartsWith,
            Symbol::EndsWith,
            Symbol::Within,
            Symbol::And,
            Symbol::Or,
            Symbol::AndEq,
            Symbol::OrEq,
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
    fn two_dots_are_an_argument_of_their_own() {
        // Whether or not there is space around them: a range is `1..5` as
        // often as it is `1 .. 5`, and `.` on its own carries a word on, so
        // the dots have to be told apart from the number they touch.
        let range = [atom("1"), atom(".."), atom("5")];
        assert_eq!(args("1..5"), range);
        assert_eq!(args("1 .. 5"), range);
        assert_eq!(args("1..=5"), [atom("1"), atom("..="), atom("5")]);
        assert_eq!(args("1 ..= 5"), [atom("1"), atom("..="), atom("5")]);
        // A single dot is still part of the number on either side.
        assert_eq!(args("1.5..2.5"), [atom("1.5"), atom(".."), atom("2.5")]);
        // A sign after them starts a number, as it does after an operator.
        assert_eq!(args("-1..-5"), [atom("-1"), atom(".."), atom("-5")]);
        // And they need nothing on either side to be read.
        assert_eq!(args(".."), [atom("..")]);
    }

    #[test]
    fn the_dots_of_a_range_are_as_wide_as_they_were_typed() {
        // Read ahead of the character being read, so the width is worked
        // out there rather than by whatever ends the atom.
        let widths = |input| {
            parse_args(input)
                .unwrap()
                .iter()
                .flat_map(ParsedArg::atoms)
                .map(|a| (a.text.clone(), a.position as usize, a.width as usize))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            widths("1..=5"),
            [
                ("1".to_owned(), 0, 1),
                ("..=".to_owned(), 1, 3),
                ("5".to_owned(), 4, 1)
            ]
        );
        assert_eq!(widths("a .. b")[1], ("..".to_owned(), 2, 2));
    }

    #[test]
    fn a_third_dot_is_unexpected() {
        // `..` is read, and the dot after it starts nothing, as a dot at the
        // start of an argument never does.
        assert_eq!(error_span("3...5"), (3, 1));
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
        // Alphanumerics, `_` and `.` make a word, and `! = < > @ & |` make a
        // run of symbols; everything else has to be quoted -- the `-` of a
        // flag included, since a leading one is a sign and so starts a word
        // of its own, and the `\` which is an escape only inside quotes.
        for input in ["a-b", "src/main.rs", "a;b", "a\\nb"] {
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
    fn an_atom_the_parens_touch_is_a_call() {
        assert_eq!(args("f(a b)"), [call("f", vec![atom("a"), atom("b")])]);
        // A call with nothing in it is still a call -- the parens are what
        // make one, not what is inside them.
        assert_eq!(args("f()"), [call("f", vec![])]);
        // Calls nest, inside a group and inside another call alike.
        assert_eq!(
            args("(f(a) b)"),
            [group(vec![call("f", vec![atom("a")]), atom("b")])]
        );
        assert_eq!(
            args("f(g(a))"),
            [call("f", vec![call("g", vec![atom("a")])])]
        );
        // And a call is an argument like any other, so the line goes on.
        assert_eq!(args("f(a) b"), [call("f", vec![atom("a")]), atom("b")]);
    }

    #[test]
    fn only_a_name_touching_the_parens_makes_a_call() {
        // A space between the two leaves them the atom and the group they
        // were before there were calls.
        assert_eq!(args("f (a)"), [atom("f"), group(vec![atom("a")])]);
        // A run of symbols is no name: `!(level)` has to stay `!` applied to
        // a group, which is what a predicate reads it as.
        assert_eq!(args("!(a)"), [atom("!"), group(vec![atom("a")])]);
        assert_eq!(args(">=(a)"), [atom(">="), group(vec![atom("a")])]);
        // A quoted atom ends at its quote, so the parens after it are a group
        // of their own.
        assert_eq!(args("'f'(a)"), [quoted("f"), group(vec![atom("a")])]);
        // A pair's value is not a name either.
        assert_eq!(args("n: v(a)"), [pair("n: v"), group(vec![atom("a")])]);
    }

    #[test]
    fn a_call_is_typed_from_its_name() {
        // The name is where the argument starts, which is what the line would
        // be cut at to rewrite it, and what an error about the call points
        // at -- the parens are the rest of the same argument.
        let (args, positions) = parse_args_and_positions("  f(a)").unwrap();
        assert_eq!(positions, [2]);
        // And pointed at over the whole of it, which is what the name is as
        // wide as; see `Atom::width`.
        assert_eq!(args[0].span(), Some((2, 4)));

        let ParsedArgKind::Call(name, inner) = &args[0].kind else {
            panic!("`f(a)` is a call");
        };
        assert_eq!(name.position, 2);
        assert_eq!(inner[0].span(), Some((4, 1)));
    }

    #[test]
    fn a_call_left_open_comes_back_with_what_was_typed_of_it() {
        // The same recovery a group gets: an unclosed call is exactly where a
        // completion has something to offer, so what parsed is carried on the
        // error rather than thrown away, and the span runs from the name.
        let Err(UserError::UnclosedParen(error, arg)) = parse_args("f(a") else {
            panic!("`f(a` leaves a call open");
        };
        assert_eq!(error.span(), (0, 3));
        assert!(!arg.closed);
        assert_eq!(forget(arg), call("f", vec![atom("a")]));

        // A call around a group around a call, all three left open.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("f((g(a") else {
            panic!("`f((g(a` leaves three open");
        };
        assert_eq!(
            forget(arg),
            call("f", vec![group(vec![call("g", vec![atom("a")])])])
        );
    }

    #[test]
    fn an_underscore_carries_a_word_on() {
        // A column name has one in it -- `thread_name` -- and so do the
        // fields of most log lines, so an underscore is part of the word
        // rather than the end of it.
        assert_eq!(args("thread_name"), [atom("thread_name")]);
        assert_eq!(args("_leading"), [atom("_leading")]);
        assert_eq!(
            args("thread_id==1"),
            [atom("thread_id"), atom("=="), atom("1")]
        );
    }

    #[test]
    fn a_quoted_atom_reads_escapes() {
        // The characters a line cannot otherwise hold at all.
        assert_eq!(args(r"'a\nb'"), [quoted("a\nb")]);
        assert_eq!(args(r"'a\tb'"), [quoted("a\tb")]);
        assert_eq!(args(r"'a\rb'"), [quoted("a\rb")]);
        assert_eq!(args(r"'a\0b'"), [quoted("a\0b")]);
        // And the two which would otherwise mean something: a backslash, and
        // the quote which would have ended the argument.
        assert_eq!(args(r"'a\\b'"), [quoted(r"a\b")]);
        assert_eq!(args(r"'it\'s'"), [quoted("it's")]);
        assert_eq!(args(r#""say \"hi\"""#), [quoted(r#"say "hi""#)]);
        // The quote which is not in use needs no escape, and takes one
        // anyway: both spellings say the same thing.
        assert_eq!(args(r#""it's""#), [quoted("it's")]);
        assert_eq!(args(r#""it\'s""#), [quoted("it's")]);
        // A backslash is one character of text once it is read, so an escaped
        // one does not escape what follows it.
        assert_eq!(args(r"'a\\' b"), [quoted(r"a\"), atom("b")]);
    }

    #[test]
    fn an_escape_which_spells_nothing_is_pointed_at() {
        // Both characters of it: the backslash alone says nothing about what
        // was wrong with it, and the letter alone reads as text which is
        // fine where it stands.
        assert_eq!(error_span(r"'a\qb'"), (2, 2));
        let Err(error) = parse_args(r"'\q'") else {
            panic!(r"`\q` spells no escape");
        };
        assert_eq!(error.message(), r"Unknown escape in arguments: `\q`");
        // The list is short on purpose, so a letter which means something in
        // some other language does not quietly mean it here.
        for input in [r"'\a'", r"'\e'", r"'\x41'", r"'\u{41}'", r"'\ '"] {
            assert!(parse_args(input).is_err(), "`{input}`");
        }
    }

    #[test]
    fn a_line_which_ends_on_a_backslash_is_an_unclosed_quote() {
        // The quote is what the user has not finished, and saying the escape
        // is unknown would be about a character they have not typed yet.
        let Err(error) = parse_args(r"'a\") else {
            panic!(r"`'a\` leaves a quote open");
        };
        assert_eq!(error.message(), "Unclosed quote in arguments");
    }

    #[test]
    fn a_quoted_atom_holds_parens_and_whitespace_without_escaping_them() {
        // Inside quotes there is nothing to end: a paren is text rather than
        // a group, and a space is text rather than the next argument.
        assert_eq!(args("'f(a b)'"), [quoted("f(a b)")]);
        assert_eq!(args("'('"), [quoted("(")]);
        assert_eq!(args("')'"), [quoted(")")]);
        // Which is what makes a field whose name has a paren-free space in it
        // reachable: `field('two words')` is one call of one name.
        assert_eq!(
            args("field('two words')"),
            [call("field", vec![quoted("two words")])]
        );
    }

    #[test]
    fn a_pair_value_reads_escapes_too() {
        // A quoted value is quoted the same way a lone atom is, so what is
        // written inside it is read the same way.
        assert_eq!(args(r"n: 'a\nb'"), [pair("n: a\nb")]);
        assert_eq!(args(r"n: 'it\'s'"), [pair("n: it's")]);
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
        // Whitespace or a comma after it closes it, and so does the `(` of a
        // group starting after it.
        assert_eq!(closed("a b "), [true, true]);
        assert_eq!(closed("a,b,"), [true, true]);
        assert_eq!(closed("a ()"), [true, true]);
        // A `(` which touches the atom makes one argument of the two, closed
        // by the `)` which ends it.
        assert_eq!(closed("a()"), [true]);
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
        /// Every atom in a line, as `(text, position)`.
        fn positions(input: &str) -> Vec<(String, usize)> {
            parse_args(input)
                .unwrap()
                .iter()
                .flat_map(ParsedArg::atoms)
                .map(|a| (a.text.clone(), a.position as usize))
                .collect()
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

    #[test]
    fn an_atom_knows_how_wide_it_was() {
        /// Every atom in a line, as `(text, position, width)`.
        fn widths(input: &str) -> Vec<(String, usize, usize)> {
            parse_args(input)
                .unwrap()
                .iter()
                .flat_map(ParsedArg::atoms)
                .map(|a| (a.text.clone(), a.position as usize, a.width as usize))
                .collect()
        }

        // A word is as wide as it is long.
        assert_eq!(widths("abc"), [("abc".to_owned(), 0, 3)]);
        // A quoted one starts after its quote and stops before the other, so
        // it is as wide as what is between them.
        assert_eq!(widths("'abc'"), [("abc".to_owned(), 1, 3)]);
        // An escape is two characters of line and one of text, which is the
        // case the width is kept for: the text alone can no longer say.
        assert_eq!(widths(r"'a\nb'"), [("a\nb".to_owned(), 1, 4)]);
        assert_eq!(widths(r"'\n\t\\'"), [("\n\t\\".to_owned(), 1, 6)]);
        assert_eq!(widths(r"'it\'s'"), [("it's".to_owned(), 1, 5)]);
        // Nothing between the quotes is nothing wide.
        assert_eq!(widths("''"), [(String::new(), 1, 0)]);
        // The last atom of a line still being typed runs to the end of it.
        assert_eq!(
            widths("a bc"),
            [("a".to_owned(), 0, 1), ("bc".to_owned(), 2, 2)]
        );
        // A call's name is as wide as the whole call, which is the one
        // argument the two of them make; see `Atom::width`.
        assert_eq!(
            widths("field('a b')"),
            [("field".to_owned(), 0, 12), ("a b".to_owned(), 7, 3)]
        );
        // A call left open runs to the end of what was typed.
        let Err(UserError::UnclosedParen(_, arg)) = parse_args("f(co") else {
            panic!("`f(co` leaves a call open");
        };
        let ParsedArgKind::Call(name, _) = &arg.kind else {
            panic!("`f(co` is a call");
        };
        assert_eq!((name.position, name.width), (0, 4));
    }

    #[test]
    fn an_argument_is_described_with_its_escapes_written_back() {
        // A message about an argument goes on the line under the carets which
        // point at it, so a newline in the argument would take the rest of
        // the sentence somewhere the user is not looking.
        fn described(input: &str) -> String {
            parse_args(input).unwrap().first().unwrap().to_string()
        }

        assert_eq!(described("abc"), "atomic argument: `abc`");
        assert_eq!(described(r"'a\nb'"), r"atomic argument: `a\nb`");
        assert_eq!(described(r"'a\tb'"), r"atomic argument: `a\tb`");
        // A backslash is written back as one too, or text holding the two
        // characters `\` and `n` would read as text holding a newline.
        assert_eq!(described(r"'a\\nb'"), r"atomic argument: `a\\nb`");
        // A quote is not escaped: nothing is quoting the text here, so
        // neither kind can end anything.
        assert_eq!(described(r"'it\'s'"), "atomic argument: `it's`");
        // The same in the two arguments which are made of others.
        assert_eq!(described(r"n: 'a\nb'"), r"named argument: `n: a\nb`");
        assert_eq!(
            described(r"f('a\nb')"),
            r"call argument: `f(atomic argument: `a\nb`)`"
        );
    }

    #[test]
    fn an_argument_is_pointed_at_over_what_was_typed_of_it() {
        fn span(input: &str) -> Option<(usize, usize)> {
            parse_args(input).unwrap().first().unwrap().span()
        }

        // The text rather than the quotes around it, which is what the error
        // is about -- but all of the text, escapes and all, so the carets
        // stop where it stops.
        assert_eq!(span("abc"), Some((0, 3)));
        assert_eq!(span("'abc'"), Some((1, 3)));
        assert_eq!(span(r"'a\nb'"), Some((1, 4)));
        // At least one character wide, since a caret of no width points at
        // nothing at all.
        assert_eq!(span("''"), Some((1, 1)));
        // A call is pointed at over the whole of it, name and parens and
        // all: the three of them are one argument. A group and a pair know
        // nowhere.
        assert_eq!(span("field(count)"), Some((0, 12)));
        assert_eq!(span("f('a b')"), Some((0, 8)));
        assert_eq!(span("(a b)"), None);
        assert_eq!(span("n: v"), None);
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
        assert_eq!(error_span("  a;b"), (3, 1));
        assert_eq!(error_span(".a"), (0, 1));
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
        // an argument, unless a number follows it there.
        for input in [">.5", ".a", ".", "n: >.5", ". 5"] {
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
    fn a_dot_and_a_number_start_an_atom() {
        // Which is how `fields` names a group of events with no message, and
        // a fraction written without the naught in front.
        assert_eq!(args(".5"), [atom(".5")]);
        assert_eq!(args("a .12 b"), [atom("a"), atom(".12"), atom("b")]);
        assert_eq!(args("(.1)").len(), 1);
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

    fn path(words: &[&str]) -> ParsedArg {
        ParsedArg::closed(ParsedArgKind::Path(Path {
            segments: words
                .iter()
                .map(|w| Atom {
                    text: (*w).to_owned(),
                    quoted: false,
                    position: 0,
                    width: 0,
                })
                .collect(),
        }))
    }

    #[test]
    fn words_joined_by_double_colons_are_one_path() {
        assert_eq!(args("a::b"), [path(&["a", "b"])]);
        assert_eq!(
            args("app::db::pool x"),
            [path(&["app", "db", "pool"]), atom("x")]
        );
        // A word of a path is a word as an atom's is: `.` and `_` carry it
        // on, and a digit starts one.
        assert_eq!(args("a_b::v1.2::3"), [path(&["a_b", "v1.2", "3"])]);
        assert_eq!(
            path(&["a", "b", "c"]).to_string(),
            "path argument: `a::b::c`"
        );
    }

    #[test]
    fn a_path_ends_where_an_atom_would() {
        assert_eq!(
            args("target==a::b"),
            [atom("target"), atom("=="), path(&["a", "b"])]
        );
        assert_eq!(
            args("a::b>>>c"),
            [path(&["a", "b"]), atom(">>>"), atom("c")]
        );
        assert_eq!(args("(a::b)"), [group(vec![path(&["a", "b"])])]);
        assert_eq!(args("a::b,c"), [path(&["a", "b"]), atom("c")]);
        assert_eq!(args("a::b'c'"), [path(&["a", "b"]), quoted("c")]);
        // It names no call: the parens touching it are a group of their own.
        assert_eq!(args("a::b(c)"), [path(&["a", "b"]), group(vec![atom("c")])]);
    }

    #[test]
    fn a_single_colon_is_still_a_pair() {
        assert_eq!(args("a: b"), [pair("a: b")]);
        assert_eq!(args("a:b"), [pair("a:b")]);
        // And quoted, a path is only text.
        assert_eq!(args("'a::b'"), [quoted("a::b")]);
    }

    #[test]
    fn a_path_is_made_of_words_only() {
        // A sign or a run of symbols names no module, so its `:` is still a
        // pair's -- whose value then cannot start with a second one.
        assert!(parse_args("-a::b").is_err());
        assert!(parse_args("==::b").is_err());
        assert!(parse_args("::a").is_err());
        assert!(parse_args("a:::b").is_err());
        assert!(parse_args("a::b:c").is_err());
    }

    #[test]
    fn a_path_ending_on_double_colons_is_only_one_still_being_typed() {
        // At the end of the arguments it is a path with an empty last word,
        // and open, as the last argument of a half-typed line is.
        let parsed = parse_args("x a::").unwrap();
        assert_eq!(normalized(parsed.clone())[1], path(&["a", ""]));
        assert!(!parsed[1].closed);
        // Anywhere else, the `::` is pointed at for the word it is missing.
        for (input, found) in [("a:: b", " "), ("a::)", ")"), ("a::==", "=")] {
            let Err(UserError::InputError(error)) = parse_args(input) else {
                panic!("`{input}` parsed");
            };
            assert_eq!(error.span(), (1, 2), "{input}");
            assert_eq!(
                error.message(),
                format!("Expected a name after `::`, found `{found}`")
            );
        }
    }

    #[test]
    fn a_path_knows_where_it_was_typed() {
        let parsed = parse_args("  ab::c::de").unwrap();
        assert_eq!(parsed[0].span(), Some((2, 9)));
        let ParsedArgKind::Path(p) = &parsed[0].kind else {
            panic!("a path");
        };
        let words: Vec<_> = p
            .segments
            .iter()
            .map(|a| (a.text.as_str(), a.position, a.width))
            .collect();
        assert_eq!(words, [("ab", 2, 2), ("c", 6, 1), ("de", 9, 2)]);
        // Where it starts, for rewriting the argument.
        let (_, positions) = parse_args_and_positions("x  ab::c").unwrap();
        assert_eq!(positions, [0, 3]);
        // And moved along with the rest of the line.
        let shifted = shift_positions(parsed, 4);
        assert_eq!(shifted[0].span(), Some((6, 9)));
    }
}
