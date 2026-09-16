use std::{fmt, str::FromStr};

use crate::{
    InputError, UserError,
    cmd::{args::ParsedArg, cmds::COMMANDS, parse::ParsedCmd},
    session::{Completion, State, ViewState},
};

pub(crate) mod args;
mod cmds;
pub(crate) mod parse;
pub(crate) mod predicate;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Column {
    Date,
    Time,
    Message,
    Span,
    Level,
    Target,
}

impl Column {
    /// Every column there is, for the searches which read all of them rather
    /// than the displayed set.
    pub const ALL: [Column; 6] = [
        Column::Date,
        Column::Time,
        Column::Message,
        Column::Span,
        Column::Level,
        Column::Target,
    ];
}

impl fmt::Display for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Column::Date => write!(f, "date"),
            Column::Time => write!(f, "time"),
            Column::Message => write!(f, "message"),
            Column::Span => write!(f, "span"),
            Column::Level => write!(f, "level"),
            Column::Target => write!(f, "target"),
        }
    }
}

impl FromStr for Column {
    type Err = String;

    fn from_str(s: &str) -> Result<Column, String> {
        match s {
            "date" => Ok(Column::Date),
            "time" => Ok(Column::Time),
            "message" => Ok(Column::Message),
            "span" => Ok(Column::Span),
            "level" => Ok(Column::Level),
            "target" => Ok(Column::Target),
            _ => Err(format!("no column named `{s}`")),
        }
    }
}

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

pub type CmdFn =
    &'static dyn Fn(State, ViewState, Vec<ParsedArg>) -> Result<(State, ViewState), UserError>;

pub struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    ///
    /// An alias may share a prefix with the name it stands for -- `cols` with
    /// `columns` -- since both spellings reach the same command; what a word
    /// must not do is reach two commands.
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

    /// The words a typed one could be finished as to name this command.
    ///
    /// A word which starts the name is finished as the name, and the aliases
    /// it also starts are left out: `col` starts both `columns` and `cols`,
    /// and the two spell one command, so offering both would be a choice
    /// between nothing. The name is the spelling the command is written under,
    /// so it is the one kept.
    ///
    /// Only when the name is out of reach do the aliases stand on their own --
    /// `q` is no part of `exit`, and finishing it as `exit` would replace what
    /// the user typed rather than carry it on.
    fn completion_names(&self, typed: &str) -> Vec<&'static str> {
        if self.name.starts_with(typed) {
            return vec![self.name];
        }
        self.aliases
            .iter()
            .copied()
            .filter(|a| a.starts_with(typed))
            .collect()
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
            // is finished as readily as the name, and a word which starts both
            // is finished as the name alone; see [`completion_names`].
            if input.ends_with(parsed.name.as_str()) {
                let words = self.completion_names(parsed.name.as_str()).into_iter();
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
    use crate::cmd::parse::{parse, parse_for_completion};
    use crate::{data::display::Data, input::InputSource};

    /// Every column there is. `Column` cannot be iterated, so a variant added
    /// without being added here is only caught by `stringify` and `value`
    /// failing to compile, not by these tests.
    const ALL_COLUMNS: [Column; 6] = [
        Column::Date,
        Column::Time,
        Column::Message,
        Column::Span,
        Column::Level,
        Column::Target,
    ];

    #[test]
    fn every_column_reads_back_from_the_name_it_prints() {
        for column in ALL_COLUMNS {
            let name = column.to_string();
            assert_eq!(name.parse::<Column>(), Ok(column), "`{name}`");
        }
    }

    #[test]
    fn the_columns_do_not_share_a_name() {
        // Two columns printing the same name would make the second one
        // unreachable, and the round trip above would still pass.
        for (i, column) in ALL_COLUMNS.iter().enumerate() {
            let name = column.to_string();
            assert!(!name.is_empty());
            assert!(
                !ALL_COLUMNS[..i].iter().any(|c| c.to_string() == name),
                "duplicate name `{name}`"
            );
        }
    }

    #[test]
    fn a_name_which_is_no_column_is_reported_with_the_name() {
        assert_eq!("".parse::<Column>(), Err("no column named ``".to_owned()));
        assert_eq!(
            "thread".parse::<Column>(),
            Err("no column named `thread`".to_owned())
        );
    }

    #[test]
    fn a_column_name_is_matched_whole_and_as_printed() {
        // Neither a prefix nor a different case: unlike a command name, which
        // is matched on a prefix as a convenience for typing, a column name
        // comes from a session file or from a command's arguments, where it
        // has to mean exactly one thing.
        for name in ["tim", "times", "Time", "TIME", " time", "time "] {
            assert!(name.parse::<Column>().is_err(), "`{name}`");
        }
    }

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
            let view_state = ViewState::new(&InputSource::None, Data::None);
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
    fn a_word_which_starts_both_a_name_and_its_alias_names_the_one_command() {
        // `col` is the start of `columns` and of `cols`, which are two
        // spellings of one command rather than two commands: the word is not
        // ambiguous, and the lookup has to find the command rather than ask
        // which of the two the user meant.
        for typed in ["c", "co", "col", "cols", "columns"] {
            let command = lookup_cmd(typed).unwrap_or_else(|e| panic!("`{typed}`: {e}"));
            assert_eq!(command.name, "columns", "`{typed}`");
        }
    }

    #[test]
    fn a_word_which_starts_both_a_name_and_its_alias_completes_to_the_name() {
        // Completing it to both would be a choice between nothing, since
        // either one names the same command; the name is what it is written
        // under, so that is the one offered.
        assert_eq!(completions("col"), ["col", "columns "]);
        assert_eq!(completions("c"), ["c", "columns "]);
        // The alias once it is no longer a prefix of the name is finished as
        // itself, as `quit` is, and the finished alias moves on to arguments
        // rather than being spelled out as the name.
        assert_eq!(completions("cols"), ["cols", "cols +", "cols -", "cols ("]);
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
