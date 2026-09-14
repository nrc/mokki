use crate::{
    InputError, UserError,
    cmd::{args::ParsedArg, cmds::COMMANDS},
    session::{Completion, State, ViewState},
};

pub(crate) mod args;
mod cmds;
pub(crate) mod predicate;

pub struct Dispatcher {}

impl Dispatcher {
    /// Find the one command a parsed line names, by its name or an alias.
    ///
    /// Matching on a prefix means a short word can name more than one command;
    /// which ones is what the user has to know to type more, so the error
    /// lists them rather than counting them.
    ///
    /// An error points at `cmd` counted from its own start, since that is all
    /// the word given here says about where it came from; [`ParsedCmd`] keeps
    /// the position it was typed at, to shift the error by.
    pub fn lookup(&self, cmd: &str) -> Result<CmdFn, UserError> {
        lookup_cmd(cmd).map(|c| c.exec)
    }

    pub fn lookup_cmd<'a>(&self, cmd: &'a str) -> Result<&'a Command, UserError> {
        lookup_cmd(cmd)
    }
}

fn lookup_cmd(cmd: &str) -> Result<&Command, UserError> {
    let matched: Vec<_> = COMMANDS.iter().filter(|c| c.matches(cmd)).collect();
    match matched.as_slice() {
        [command] => Ok(command),
        [] => Err(InputError::new(
            0,
            cmd.chars().count(),
            format!("no command matches `{}`", cmd),
        )
        .into()),
        _ => {
            let names = matched.iter().map(|c| c.name.to_owned()).collect();
            Err(InputError::with_suggestions(
                0,
                cmd.chars().count(),
                format!("`{}` is ambiguous", cmd),
                "could be any of",
                names,
            )
            .into())
        }
    }
}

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

pub type CmdFn =
    &'static dyn Fn(State, ViewState, Vec<ParsedArg>) -> Result<(State, ViewState), UserError>;

pub struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    aliases: &'static [&'static str],
    help: &'static str,
    signature: &'static str,
    exec: CmdFn,
    complete_arg: &'static dyn Fn(usize, Option<&ParsedArg>) -> Completion,
}

impl Command {
    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    fn matches(&self, typed: &str) -> bool {
        self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
    }

    /// What the typed line could become, whole lines for the prompt to be
    /// replaced with.
    ///
    /// The line as it stands is the first of them, so that cycling through
    /// the list comes back round to what the user typed rather than having to
    /// be left to get back to it. It is not a completion, which is why the
    /// cycle starts at the one after it.
    pub fn completions(&self, parsed: &ParsedCmd, input: &str) -> Completion {
        let mut result = vec![input.to_owned()];
        if parsed.args.is_empty() {
            // The command word, while the line still ends in it: what comes
            // next is the rest of the word rather than an argument. An alias
            // is finished as readily as the name -- `q` is the start of
            // `quit`, and finishing it as `exit` would replace what the user
            // typed rather than carry it on -- and a word which starts both is
            // offered as both.
            if input.ends_with(parsed.name.as_str()) {
                let words = [self.name].into_iter().chain(self.aliases.iter().copied());
                // With the space which follows a finished word: the command
                // is named, and what comes next is its arguments.
                let finished: Vec<String> = words
                    .filter_map(|w| w.strip_prefix(parsed.name.as_str()))
                    .filter(|rest| !rest.is_empty())
                    .map(|rest| format!("{input}{rest} "))
                    .collect();
                if !finished.is_empty() {
                    result.extend(finished);
                    return Completion::Suggestions(result);
                }
            }

            // Otherwise the word is finished and there are no arguments yet,
            // so what is being asked for is the first one, which falls out of
            // the same rule the rest of them follow.
        }

        // Which argument the candidates are for, and what they are written
        // after. An argument the user is still in the middle of is the one
        // being completed, and a candidate replaces it from where it started;
        // once it is closed the line has moved on, so what is asked for is the
        // argument after it, written after the line -- with the space which
        // separates them, if the user has not typed one.
        let (index, arg, prefix) = match parsed.args.last() {
            Some(last) if !last.closed => {
                let index = parsed.args.len() - 1;
                (
                    index,
                    Some(last),
                    input[..parsed.arg_positions[index]].to_owned(),
                )
            }
            _ => {
                let separator = if input.ends_with(char::is_whitespace) {
                    ""
                } else {
                    " "
                };
                (parsed.args.len(), None, format!("{input}{separator}"))
            }
        };

        match (self.complete_arg)(index, arg) {
            Completion::None => Completion::None,
            Completion::Suggestions(s) => {
                result.extend(s.into_iter().map(|a| format!("{prefix}{a}")));
                Completion::Suggestions(result)
            }
            Completion::Placeholder(s, l) => Completion::Placeholder(format!("{prefix}{s}"), l),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::NoInput;

    #[test]
    fn every_command_has_a_distinct_name() {
        // The name is how a typed line finds its command, so two commands
        // sharing one would make the second unreachable.
        for (i, command) in COMMANDS.iter().enumerate() {
            assert!(!command.name.is_empty());
            assert!(!COMMANDS[..i].iter().any(|c| c.name == command.name));
        }
    }

    #[test]
    fn no_alias_collides_with_a_name_or_another_alias() {
        // An alias is matched exactly as a name is, so one shared by two
        // commands is ambiguous however much of it is typed -- the dispatcher
        // would reject it rather than pick one.
        let names = || {
            COMMANDS
                .iter()
                .flat_map(|c| [c.name].into_iter().chain(c.aliases.iter().copied()))
        };
        for (i, name) in names().enumerate() {
            assert!(!name.is_empty());
            assert!(
                !names().take(i).any(|n| n == name),
                "duplicate name `{name}`"
            );
        }
    }

    #[test]
    fn a_command_is_found_by_an_alias_as_well_as_by_its_name() {
        // `q` is a prefix of no command name at all; it only reaches `exit`
        // through the alias.
        for typed in ["exit", "e", "quit", "q"] {
            let exec = Dispatcher {}.lookup(typed).unwrap();
            let view_state = ViewState::new(&NoInput, crate::display::Data::None);
            let (_, view) = exec(State::default(), view_state, Vec::new()).unwrap();
            assert!(view.terminate, "`{typed}` did not reach exit");
        }
    }

    /// What tab finds for a line which names one command.
    fn completion(input: &str) -> Completion {
        let parsed = parse_for_completion(input).unwrap().unwrap();
        lookup_cmd(&parsed.name)
            .unwrap_or_else(|e| panic!("`{input}` names no one command: {e}"))
            .completions(&parsed, input)
    }

    /// The lines tab could put in the prompt, for the lines which have a list
    /// of them.
    fn completions(input: &str) -> Vec<String> {
        completion(input).suggestions().to_vec()
    }

    #[test]
    fn a_finished_argument_is_followed_rather_than_rewritten() {
        // The space after `+time` closes it, so what tab is being asked for is
        // the argument after it -- `columns` takes only one, so there is
        // nothing to offer rather than `+time` to complete again.
        assert_eq!(completion("columns +time "), Completion::None);
        // Without the space it is still being typed, and it is the argument
        // the candidates replace.
        assert_eq!(
            completions("columns +tim"),
            ["columns +tim", "columns +time "]
        );
    }

    #[test]
    fn a_name_inside_a_group_is_followed_by_the_next_one() {
        // The same inside a group: `(time ` is waiting for a second column,
        // not still typing the first, so the names already in it are kept and
        // a new one is added.
        let after = completions("columns (time ");
        assert!(
            after.contains(&"columns (time date ".to_owned()),
            "{after:?}"
        );
        // Closing the group is one of the ways it can go on, since there is
        // nothing half-typed in it to throw away.
        assert!(after.contains(&"columns (time )".to_owned()), "{after:?}");
        // The line as it stands leads the list, and every candidate behind
        // it adds a name rather than finishing `time` again.
        assert_eq!(after[0], "columns (time ");
        assert!(
            after[1..].iter().all(|c| c.len() > after[0].len()),
            "{after:?}"
        );
    }

    #[test]
    fn enter_closes_the_last_argument_of_a_line() {
        // A line which was submitted has nothing left to type: the argument at
        // the end of it is as finished as the ones before it, whatever ended
        // them.
        let parsed = parse("columns +time").unwrap().unwrap();
        assert!(parsed.args.last().unwrap().closed);
        // While it is being typed it is still open, which is what tab reads.
        let parsed = parse_for_completion("columns +time").unwrap().unwrap();
        assert!(!parsed.args.last().unwrap().closed);
    }

    #[test]
    fn a_group_is_completed_while_its_paren_is_still_open() {
        // A group is only an argument once it closes, so a group being typed
        // is a parse error and would otherwise have nothing to complete; the
        // `(` is part of the argument, so the whole of it is replaced.
        assert_eq!(
            completions("columns (ti"),
            ["columns (ti", "columns (time "]
        );
        // The names already in the group are kept in front of the one being
        // typed.
        assert_eq!(
            completions("columns (time me"),
            ["columns (time me", "columns (time message "]
        );
        // Nothing typed inside it yet: every column is still a candidate.
        assert!(completions("columns (").contains(&"columns (time ".to_owned()));
        // Even with nothing in it: `()` is the empty set of columns, and it
        // is a line the user may well mean to type.
        assert!(completions("columns (").contains(&"columns ()".to_owned()));
        // Not while a name is half-typed, though -- closing there would drop
        // what the user is in the middle of.
        assert!(!completions("columns (ti").iter().any(|c| c.ends_with(')')));
    }

    #[test]
    fn a_sign_inside_a_group_is_kept_by_the_completion() {
        // `sort` reads a sign on each column of a set, and the sign is part of
        // what was typed, so finishing the name must not drop it.
        assert_eq!(
            completions("sort (time -me"),
            ["sort (time -me", "sort (time -message "]
        );
    }

    #[test]
    fn an_argument_in_front_of_an_open_group_is_still_read() {
        // The parse which failed kept none of the arguments, so they are read
        // again from the text in front of the paren -- the group is the last
        // argument, not the first.
        let parsed = parse_for_completion("sort a (ti").unwrap().unwrap();
        assert_eq!(parsed.name, "sort");
        assert_eq!(parsed.args.len(), 2);
        // The offset of the `(`, so that the line is cut where the group was
        // opened.
        assert_eq!(parsed.arg_positions, [5, 7]);
    }

    #[test]
    fn a_line_which_is_wrong_some_other_way_still_does_not_parse() {
        // Only an open group is a line being typed; a stray character is a
        // mistake whether or not the user is still typing.
        assert!(parse_for_completion("sort a;b").is_err());
        assert!(parse_for_completion("sort 'x").is_err());
        // A line which opens with a paren is not an open group at all: the
        // first word is the command word, whatever it is spelled with, and
        // `(a` names no command.
        let parsed = parse_for_completion("  (a b").unwrap().unwrap();
        assert_eq!(parsed.name, "(a");
    }

    #[test]
    fn the_rest_of_a_half_typed_command_word_is_a_completion() {
        // A candidate is a whole line rather than the part which is missing,
        // since taking one replaces the prompt.
        assert_eq!(completions("he"), ["he", "help "]);
        assert_eq!(completions("  he"), ["  he", "  help "]);
    }

    #[test]
    fn a_half_typed_alias_completes_to_the_alias() {
        // `q` reaches `exit` through `quit`, and `quit` is what it is the
        // start of: completing it to `exit` would take away what was typed
        // instead of carrying it on.
        assert_eq!(completions("q"), ["q", "quit "]);
        assert_eq!(completions("qui"), ["qui", "quit "]);
        // The name is still finished as the name, for the command which has
        // an alias as much as for the ones which do not.
        assert_eq!(completions("ex"), ["ex", "exit "]);
        assert_eq!(completions("so"), ["so", "sort "]);
    }

    #[test]
    fn a_finished_command_word_is_not_completed_again() {
        // The line ends in a space, so the word is done and what is being
        // asked for is an argument; carrying the word on here would spell it
        // across the space -- `he ` as `he lp`.
        assert!(
            !completions("he ").iter().any(|c| c.contains("he lp")),
            "{:?}",
            completions("he ")
        );
    }

    #[test]
    fn a_first_argument_is_offered_after_the_line_rather_than_over_it() {
        // `help` completes its argument with the command names. The word
        // which was typed has to survive, or taking a candidate would leave a
        // line which runs a different command.
        assert!(completions("help").contains(&"help exit ".to_owned()));
        // The space which separates them is put in only when the user has not
        // typed one.
        assert!(completions("help ").contains(&"help exit ".to_owned()));
    }

    #[test]
    fn a_later_argument_is_the_only_part_of_the_line_replaced() {
        assert_eq!(completions("help ex"), ["help ex", "help exit "]);
        // Including the whitespace in front of it, which is one separator to
        // the parser and several characters in the line.
        assert_eq!(completions("help   ex"), ["help   ex", "help   exit "]);
    }

    #[test]
    fn a_command_which_takes_free_text_offers_a_placeholder() {
        // There is no list of search terms to offer, so what comes back is
        // the shape of what belongs there: the whole line, and how much of
        // its end is the placeholder rather than the user's own text.
        assert_eq!(
            completion("search"),
            Completion::Placeholder("search <TERM?>".to_owned(), 7)
        );
        // The space which separates them is put in only when the user has not
        // typed one, as it is for a list of suggestions.
        assert_eq!(
            completion("search "),
            Completion::Placeholder("search <TERM?>".to_owned(), 7)
        );
    }

    #[test]
    fn a_command_with_nothing_to_offer_completes_to_nothing() {
        // `exit` takes no arguments, and the word is finished, so there is
        // neither a list nor a placeholder -- and nothing is `None` rather
        // than a list holding only the line as it stands.
        assert_eq!(completion("exit"), Completion::None);
    }

    #[test]
    fn the_line_as_it_stands_is_the_first_candidate() {
        // Not a completion, which is why the prompt opens on the one after
        // it; it is in the list so that cycling comes back round to what was
        // typed rather than having to be left to get there.
        for input in ["he", "help", "help ", "help ex"] {
            assert_eq!(completions(input).first().map(String::as_str), Some(input));
        }
    }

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
                    args::ParsedArgKind::Atom(_, _, p) => out.push(*p),
                    args::ParsedArgKind::Group(g) => walk(g, out),
                    args::ParsedArgKind::Pair(..) => {}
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

    #[test]
    fn an_error_about_the_command_word_is_pointed_at_it() {
        // Counted from the word itself, since that is all `lookup` is given;
        // it is the parsed line which knows where the word was typed, and
        // whoever holds both puts them together.
        let Err(error) = Dispatcher {}.lookup("zzz") else {
            panic!("`zzz` names no command");
        };
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        assert_eq!(e.span(), (0, 3));
        assert_eq!(parse("  sort x").unwrap().unwrap().name_position, 2);
    }

    #[test]
    fn a_word_which_names_no_command_is_reported_with_the_word() {
        // A command is a function, which is not `Debug`, so the error comes
        // out by pattern rather than through `unwrap_err`.
        let Err(error) = Dispatcher {}.lookup("zzz") else {
            panic!("`zzz` names no command");
        };
        assert_eq!(error.message(), "no command matches `zzz`");
    }

    #[test]
    fn a_word_which_names_several_commands_lists_them() {
        // The empty name is a prefix of every command, which is the only way
        // to be ambiguous while no two commands share a prefix. It cannot be
        // typed -- `parse` gives back nothing for a blank line -- so the
        // command is built here rather than parsed.
        let Err(error) = Dispatcher {}.lookup("") else {
            panic!("the empty name matches every command");
        };
        // The names are suggestions now rather than part of the message, so
        // it is the line of suggestions which has to name every one of them.
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        let suggestions = e.suggestion_line().expect("the commands it could be");
        for command in &COMMANDS {
            assert!(suggestions.contains(command.name), "{suggestions}");
        }
    }
}
