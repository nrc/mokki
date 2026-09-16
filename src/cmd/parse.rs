use crate::{
    UserError,
    cmd::args::{self, ParsedArg},
};

/// Read a line the user has finished typing as a command, or `None` when there
/// is no command in it.
///
/// A blank line is not a mistake to report -- pressing enter at an empty
/// prompt is how a user looks at what is already on the screen -- so it comes
/// back as `None` rather than as an error.
///
/// Every argument of such a line is closed: the enter which submitted it ends
/// the last one as surely as a space would have.
pub fn parse(input: &str) -> Result<Option<ParsedCmd>, UserError> {
    let mut parsed = parse_partial(input)?;
    if let Some(last) = parsed.as_mut().and_then(|p| p.args.last_mut()) {
        last.closed = true;
    }
    Ok(parsed)
}

/// The same, for a line as far as it has been typed: an argument the user is
/// still in the middle of comes back open.
fn parse_partial(input: &str) -> Result<Option<ParsedCmd>, UserError> {
    let rest = input.trim_start();
    // What was cut off the front before the arguments were parsed: the spaces
    // the line was indented by, and the word the user typed for the command.
    // That word is what has to be counted, not the command it names -- `col`
    // and `columns` both reach `columns`, and an argument after `col` is four
    // characters further left.
    let indent = input.chars().count() - rest.chars().count();
    match rest.split_whitespace().next() {
        Some(s) => {
            let offset = indent + s.chars().count();
            // The arguments alone, and where they start in the line: the
            // positions they come back with are counted from here, and are
            // put back into the line below.
            let text = &rest[s.len()..];
            let text_start = input.len() - text.len();
            let (args, positions) =
                args::parse_args_and_positions(text).map_err(|e| e.shift(offset))?;
            Ok(Some(ParsedCmd {
                name: s.to_owned(),
                name_position: indent,
                args: args::shift_positions(args, offset),
                arg_positions: positions
                    .into_iter()
                    .map(|p| text_start + byte_offset(text, p))
                    .collect(),
            }))
        }
        None => Ok(None),
    }
}

/// The same, for a line which is still being typed.
///
/// A group left open is read as the argument being typed rather than as a
/// mistake: `columns (time me` is not a line to run, but it is a line to
/// complete, and it is the only parse error which is. Everything else is
/// handed back as it is.
///
/// The arguments before the open paren are read again from the text in front
/// of it, since the parse which failed kept none of them, and the group itself
/// goes on the end as the last argument -- the one a completion rewrites.
pub fn parse_for_completion(input: &str) -> Result<Option<ParsedCmd>, UserError> {
    let (e, group) = match parse_partial(input) {
        Err(UserError::UnclosedParen(e, group)) => (e, group),
        parsed => return parsed,
    };

    // The span starts at the paren which was left open, which is where the
    // argument being typed starts.
    let (open, _) = e.span();
    // Read as a finished line: the `(` which follows what is in front of it
    // closes the argument before it as much as a space would.
    let before: String = input.chars().take(open).collect();
    let Some(mut parsed) = parse(&before)? else {
        // Nothing but the group: there is no command word to complete against.
        return Ok(None);
    };
    parsed.args.push(group);
    parsed.arg_positions.push(byte_offset(input, open));

    Ok(Some(parsed))
}

/// Where the character at `position` starts, in bytes.
///
/// Positions are counted in characters, which is what the caret under the line
/// needs; a completion cuts the line in two at the argument it is rewriting,
/// and slicing a `str` needs bytes.
fn byte_offset(text: &str, position: usize) -> usize {
    text.char_indices()
        .nth(position)
        .map_or(text.len(), |(offset, _)| offset)
}

pub struct ParsedCmd {
    pub name: String,
    /// Where the name was typed, which is where the line starts once its
    /// indent is counted. Kept so that an error about the name -- one which
    /// matches no command, or too many -- can be pointed at it.
    pub name_position: usize,
    pub args: Vec<ParsedArg>,
    /// The byte offset of each argument, counted from the start of the whole
    /// line the user typed.
    ///
    /// Invariant `args.len() == arg_positions.len()`
    pub arg_positions: Vec<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::ParsedArgKind;

    #[test]
    fn a_line_with_no_command_in_it_parses_as_nothing() {
        // Enter at an empty prompt, or on a line of spaces: there is nothing
        // to run, and nothing the user did wrong.
        for typed in ["", "   ", "\t "] {
            assert!(parse(typed).unwrap().is_none(), "{typed:?}");
        }
    }

    /// Where each of a line's arguments starts, groups flattened.
    fn positions(input: &str) -> Vec<usize> {
        fn walk(args: &[ParsedArg], out: &mut Vec<usize>) {
            for a in args {
                match &a.kind {
                    ParsedArgKind::Atom(a) => out.push(a.position as usize),
                    ParsedArgKind::Group(g) => walk(g, out),
                    ParsedArgKind::Pair(..) => {}
                }
            }
        }

        let mut out = Vec::new();
        walk(&parse(input).unwrap().unwrap().args, &mut out);
        out
    }

    #[test]
    fn an_argument_is_positioned_in_the_whole_line() {
        // The arguments are parsed out of a slice of the line, so without the
        // command word put back the caret would point at the command.
        assert_eq!(positions("sort time"), [5]);
        assert_eq!(positions("sort (time level)"), [6, 11]);
    }

    #[test]
    fn an_argument_is_positioned_after_the_word_which_was_typed() {
        // The word, not the command it names: a prefix reaches the same
        // command from fewer characters, and everything after it moves left
        // by what was left out.
        assert_eq!(positions("columns time"), [8]);
        assert_eq!(positions("column time"), [7]);
        assert_eq!(positions("col time"), [4]);
        assert_eq!(positions("c time"), [2]);
    }

    #[test]
    fn the_spaces_around_the_command_word_are_counted() {
        // A run of spaces is one separator to the parser and many characters
        // on the screen, and the caret has to land on the screen.
        assert_eq!(positions("sort  time"), [6]);
        assert_eq!(positions("sort \t time"), [7]);
        // Indenting the line moves the command word along with the argument.
        assert_eq!(positions("  sort time"), [7]);
        assert_eq!(positions("  sort   time"), [9]);
    }

    /// Where each of a line's outermost arguments starts, in bytes.
    fn arg_positions(input: &str) -> Vec<usize> {
        parse(input).unwrap().unwrap().arg_positions
    }

    #[test]
    fn an_argument_is_offset_into_the_whole_line() {
        // What a completion slices the line at, so the offsets are into the
        // line the user typed rather than into the arguments alone.
        assert_eq!(arg_positions("sort time"), [5]);
        assert_eq!(arg_positions("sort time level"), [5, 10]);
        // The word which was typed, not the command it names, and the spaces
        // around it -- as the character positions are counted too.
        assert_eq!(arg_positions("  c   time level"), [6, 11]);
    }

    #[test]
    fn an_argument_is_offset_from_where_it_was_typed() {
        // Not from where its text begins: what replaces an argument has to
        // replace the quote or the paren it was written with, or the line it
        // is put back into would keep them.
        assert_eq!(arg_positions("search 'a b'"), [7]);
        assert_eq!(arg_positions("sort (time level) x"), [5, 18]);
        assert_eq!(arg_positions("filter n: v x"), [7, 12]);
        // A run of symbols is an argument of its own, with or without the
        // whitespace which would have separated it from the word before it.
        assert_eq!(arg_positions("filter a>=b"), [7, 8, 10]);
    }

    #[test]
    fn an_argument_is_offset_in_bytes() {
        // The one place positions are counted in bytes rather than in
        // characters: the line is sliced at them, and `str` is indexed by
        // bytes. `é` is two of them, so the argument after it is one further
        // along than its character position.
        assert_eq!(positions("search é x"), [7, 9]);
        assert_eq!(arg_positions("search é x"), [7, 10]);
    }

    #[test]
    fn every_argument_has_an_offset() {
        // The invariant `ParsedCmd` is written with: a command reads its
        // arguments by index, and an offset missing from the middle would
        // point the rest of them at the wrong words.
        for input in [
            "sort",
            "sort time",
            "sort (a b) 'c d' n: v e",
            "filter a>=b & (c | d)",
            "columns ()",
        ] {
            let parsed = parse(input).unwrap().unwrap();
            assert_eq!(parsed.args.len(), parsed.arg_positions.len(), "{input:?}");
        }
    }

    #[test]
    fn an_offset_lands_on_the_argument_it_belongs_to() {
        // The offsets and the arguments have to agree about which is which,
        // which the lengths alone do not say.
        let input = "sort (time level) 'a b' n: v";
        let parsed = parse(input).unwrap().unwrap();
        let starts: Vec<&str> = parsed.arg_positions.iter().map(|p| &input[*p..]).collect();
        assert_eq!(starts, ["(time level) 'a b' n: v", "'a b' n: v", "n: v"]);
    }

    #[test]
    fn an_error_in_the_arguments_is_positioned_in_the_whole_line() {
        // The span of a failed parse needs putting back into the line for the
        // same reason the position of one which parsed does: the arguments
        // were read out of a slice, and the caret is drawn against the line.
        let Err(UserError::InputError(e)) = parse("sort a;b") else {
            panic!("`;` is not an argument character");
        };
        assert_eq!(e.span(), (6, 1));
        // Again from the word which was typed rather than the one it names.
        let Err(UserError::InputError(e)) = parse("  c 'x") else {
            panic!("the quote is unclosed");
        };
        assert_eq!(e.span(), (4, 2));
    }
}
