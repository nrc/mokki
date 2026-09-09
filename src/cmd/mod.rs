use crate::{
    InputError, UserError,
    cmd::{args::ParsedArg, cmds::COMMANDS},
    session::{State, ViewState},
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
            // The names go in as suggestions rather than in the message: they
            // are what the user has to pick from to type more, which is a
            // list to read down, not a sentence to read through.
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

/// Read a typed line as a command, or `None` when there is no command in it.
///
/// A blank line is not a mistake to report -- pressing enter at an empty
/// prompt is how a user looks at what is already on the screen -- so it comes
/// back as `None` rather than as an error.
pub fn parse(input: &str) -> Result<Option<ParsedCmd>, UserError> {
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
            let args = args::parse_args(&rest[s.len()..]).map_err(|e| e.shift(offset))?;
            Ok(Some(ParsedCmd {
                name: s.to_owned(),
                name_position: indent,
                args: args::shift_positions(args, offset),
            }))
        }
        None => Ok(None),
    }
}

pub struct ParsedCmd {
    pub name: String,
    /// Where the name was typed, which is where the line starts once its
    /// indent is counted. Kept so that an error about the name -- one which
    /// matches no command, or too many -- can be pointed at it.
    pub name_position: usize,
    pub args: Vec<ParsedArg>,
}

pub type CmdFn =
    &'static dyn Fn(State, ViewState, Vec<ParsedArg>) -> Result<(State, ViewState), UserError>;

struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    aliases: &'static [&'static str],
    help: &'static str,
    signature: &'static str,
    exec: CmdFn,
}

impl Command {
    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    fn matches(&self, typed: &str) -> bool {
        self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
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
                match a {
                    ParsedArg::Atom(_, _, p) => out.push(*p),
                    ParsedArg::Group(g) => walk(g, out),
                    ParsedArg::Pair(..) => {}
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
