use std::{fmt, str::FromStr};

use crate::{
    InputError, UserError,
    cmd::{
        args::{ParsedArg, ParsedArgKind, push_escaped, shown},
        cmds::COMMANDS,
        parse::ParsedCmd,
        predicate::Predicate,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, State},
};

pub(crate) mod args;
mod cmds;
pub(crate) mod parse;
pub(crate) mod predicate;

/// A column of the table: one of the things every event has a place for, or a
/// field out of the ones the log line carried; see [`Column::Field`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Column {
    Date,
    Time,
    Message,
    Span,
    Level,
    Target,
    Filename,
    Line,
    Location,
    Thread,
    ThreadName,
    ThreadId,
    /// One of the fields tracing put in the event, by name: `field(count)`.
    ///
    /// Not in [`Column::ALL`], and not one of the names below: which fields
    /// there are is not known until the events have been read, so this is the
    /// one column named by what is in it rather than by what it is.
    Field(String),
}

impl Column {
    /// Every column there is, for the searches which read all of them rather
    /// than the displayed set.
    pub const ALL: [Column; 12] = [
        Column::Date,
        Column::Time,
        Column::Message,
        Column::Span,
        Column::Level,
        Column::Target,
        Column::Filename,
        Column::Line,
        Column::Location,
        Column::Thread,
        Column::ThreadName,
        Column::ThreadId,
    ];
}

impl Column {
    /// The name a column is typed and printed as, or `None` for a field
    /// column, which is named by a call; see [`Column::Field`].
    fn keyword(&self) -> Option<&'static str> {
        Some(match self {
            Column::Date => "date",
            Column::Time => "time",
            Column::Message => "message",
            Column::Span => "span",
            Column::Level => "level",
            Column::Target => "target",
            Column::Filename => "filename",
            Column::Line => "line",
            Column::Location => "location",
            Column::Thread => "thread",
            Column::ThreadName => "thread_name",
            Column::ThreadId => "thread_id",
            Column::Field(_) => return None,
        })
    }
}

impl fmt::Display for Column {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // As it has to be typed, quotes and all, which is also how
            // `FromStr` reads it back.
            Column::Field(name) => write!(f, "{FIELD_CALL}({})", cmds::typed(name)),
            column => f.write_str(column.keyword().expect("only a field has no keyword")),
        }
    }
}

impl FromStr for Column {
    type Err = String;

    fn from_str(s: &str) -> Result<Column, String> {
        if let Some(column) = Column::ALL.iter().find(|c| c.keyword() == Some(s)) {
            return Ok(column.clone());
        }
        // `field(name)`, or any prefix of the word: `f(name)` is the same
        // column, the way a command word is found by a prefix.
        match parse_field(s) {
            Some(name) => Ok(Column::Field(name)),
            // Shown rather than pasted in: the name came from a line the user
            // typed, so it can hold anything a quoted argument can.
            None => Err(format!("no column named `{}`", shown(s))),
        }
    }
}

/// The field name out of `field(name)`, for [`Column`]'s `FromStr`.
fn parse_field(s: &str) -> Option<String> {
    parse_call(s, FIELD_CALL)
}

/// The id out of `group(id)`: the group of events `fields by event` lists
/// under that id, standing for the fields it carries.
///
/// Not a [`Column`]: which fields those are depends on the events read, so a
/// group is read into its fields where it is typed; see
/// [`cmds::read_columns`].
pub(crate) fn parse_group(s: &str) -> Option<String> {
    parse_call(s, GROUP_CALL)
}

/// What is between the parens of a call of `call`, written as `s`.
///
/// The word in front of the parens is matched on a prefix, so `f(name)` and
/// `fie(name)` are the same column: there is one call to write, so a prefix of
/// it is not ambiguous the way a prefix of a column name would be. `field` and
/// `group` start with different letters, so neither is a prefix of the other.
fn parse_call(s: &str, call: &str) -> Option<String> {
    let inner = s.strip_suffix(')')?;
    let (word, name) = inner.split_once('(')?;
    // A word of nothing would make `(name)` a call.
    if word.is_empty() || !call.starts_with(word) {
        return None;
    }
    // What is in the quotes, for a name which has to have them. One without is
    // taken as it is, spaces and all, which is how session files used to be
    // written -- but not with a paren in it, nor with nothing in it at all.
    match name.starts_with(['\'', '"']) {
        true => match args::parse_args(name).ok()?.as_slice() {
            [arg] => match &arg.kind {
                ParsedArgKind::Atom(a) => Some(a.text.clone()),
                _ => None,
            },
            _ => None,
        },
        false => (!name.is_empty() && !name.contains(['(', ')'])).then(|| name.to_owned()),
    }
}

/// The word in front of the parens of a field column, which is what
/// [`Column::Field`] prints and what [`parse_field`] reads a prefix of.
pub(crate) const FIELD_CALL: &str = "field";

/// The word in front of the parens of a group of fields; see [`parse_group`].
pub(crate) const GROUP_CALL: &str = "group";

/// The text an argument names a column with, and where in the line it was
/// typed as `(position, width)`.
///
/// A word is its own text; a call is written back out the way [`Column`]
/// prints and reads a field column, so both paths meet at the same `FromStr`
/// and a sign in front of the name is still in front of it. `None` for the
/// arguments which name no column at all.
///
/// The span is where it was typed rather than how long the text is: a call
/// written back out is not the line it was written from -- its spacing is
/// gone -- and a caret has to cover what the user can see.
pub(crate) fn column_text(arg: &ParsedArg) -> Option<(String, usize, usize)> {
    match &arg.kind {
        ParsedArgKind::Atom(a) => Some((
            a.text.clone(),
            a.position as usize,
            (a.width as usize).max(1),
        )),
        ParsedArgKind::Call(name, args) => {
            let inner: Vec<String> = args
                .iter()
                .map(|a| match &a.kind {
                    ParsedArgKind::Atom(a) => cmds::typed(&a.text),
                    // Written out as it reads, so that the error names what
                    // was typed rather than something shorter.
                    other => other.to_string(),
                })
                .collect();
            Some((
                format!("{}({})", name.text, inner.join(", ")),
                name.position as usize,
                (name.width as usize).max(1),
            ))
        }
        ParsedArgKind::Group(_) | ParsedArgKind::Pair(..) | ParsedArgKind::Path(_) => None,
    }
}

/// `input` as the history keeps it, if it names a command; see
/// [`Command::canonical`].
pub(crate) fn canonical_line(input: &str) -> Option<String> {
    let parsed = parse::parse(input).ok()??;
    let command = lookup_cmd(&parsed.name).ok()?;
    Some(command.canonical(&parsed, input))
}

/// Every command a typed word names when a line is run; see
/// [`Command::matches`].
fn matching_cmds(cmd: &str) -> Vec<&Command> {
    COMMANDS.iter().filter(|c| c.matches(cmd)).collect()
}

/// Every command a typed word could be finished into, which is the question
/// tab asks; see [`Command::completion_matches`].
fn completion_cmds(cmd: &str) -> Vec<&Command> {
    COMMANDS
        .iter()
        .filter(|c| c.completion_matches(cmd))
        .collect()
}

/// Find the one command a typed word names, by its name or an alias.
///
/// A word which spells a whole name or alias is not ambiguous, however many
/// longer names it starts. An error points at `cmd` counted from its own start;
/// [`ParsedCmd`] keeps the position it was typed at, to shift the error by.
pub(crate) fn lookup_cmd(cmd: &str) -> Result<&Command, UserError> {
    let matched = matching_cmds(cmd);
    match matched.as_slice() {
        [command] => Ok(command),
        [] => Err(no_such_cmd(cmd)),
        // A word which is a whole name or alias of one of them names that one:
        // `h` is written down as an alias of `help`, so it says which command
        // is meant even though `history` starts with it too. At most one
        // command can be spelled `cmd`, since no two share a name or an alias.
        _ => match matched.iter().find(|c| c.is_named(cmd)) {
            Some(command) => Ok(command),
            None => Err(ambiguous_cmd(cmd, &matched)),
        },
    }
}

/// The command a word names while it is still being typed.
///
/// Unlike [`lookup_cmd`], a word which is a whole alias does not settle it: `h`
/// runs `help`, and it is also the start of `history`, so tab has both of them
/// to offer -- the user may be one letter into either.
pub(crate) fn lookup_cmd_for_completion(cmd: &str) -> Result<&Command, UserError> {
    match completion_cmds(cmd).as_slice() {
        [command] => Ok(command),
        [] => Err(no_such_cmd(cmd)),
        matched => Err(ambiguous_cmd(cmd, matched)),
    }
}

fn no_such_cmd(cmd: &str) -> UserError {
    InputError::new(
        0,
        cmd.chars().count(),
        format!("no command matches `{}`", cmd),
    )
    .into()
}

/// The words a typed command word could be finished as, each command's
/// spelled the way [`Command::completion_names`] picks.
pub(crate) fn completion_words(cmd: &str) -> Vec<&'static str> {
    completion_cmds(cmd)
        .into_iter()
        .flat_map(|c| c.completion_names(cmd))
        .collect()
}

fn ambiguous_cmd(cmd: &str, matched: &[&Command]) -> UserError {
    let names = matched
        .iter()
        .flat_map(|c| c.completion_names(cmd))
        .map(str::to_owned)
        .collect();
    InputError::with_suggestions(
        0,
        cmd.chars().count(),
        format!("`{}` is ambiguous", cmd),
        "could be any of",
        names,
    )
    .into()
}

/// Whether `text` is the one character `c` and nothing else.
fn is_only(text: &str, c: char) -> bool {
    let mut chars = text.chars();
    chars.next() == Some(c) && chars.next().is_none()
}

/// Put quotes around a piece of text, so that it reads back as one argument
/// holding exactly that text.
///
/// In `preferred` quotes unless the text holds that quote and not the other,
/// in which case the other: `"it's"` reads better than `'it\'s'`. Text holding
/// both is written in `preferred` with its own quotes escaped, as is anything
/// a line cannot hold -- a newline, a backslash.
pub(crate) fn quote(text: &str, preferred: char) -> String {
    let other = if preferred == '\'' { '"' } else { '\'' };
    // The quote the text does not hold, when there is one: text with an
    // apostrophe in it reads better in double quotes than with an escape.
    let quote = match text.contains(preferred) && !text.contains(other) {
        true => other,
        false => preferred,
    };

    let mut result = String::with_capacity(text.len() + 2);
    result.push(quote);
    push_escaped(&mut result, text, Some(quote));
    result.push(quote);

    result
}

/// The line which sets the filter to `filter`, or clears it for `None`: what a
/// side bar or a key which changes the filter runs, rather than setting it
/// directly, so that it is a frame in the history like any other filter, and
/// saved.
pub(crate) fn filter_line(filter: Option<Predicate>) -> String {
    match filter {
        Some(filter) => format!("filter {filter}"),
        None => "filter".to_owned(),
    }
}

/// Squeeze every run of whitespace down to one space, and take the whitespace
/// off both ends.
///
/// Whitespace inside a quoted string is left as it was: it is text the user
/// meant, not the gap between one argument and the next, and a search term is
/// not the same term with its spaces squeezed out. A string left open cannot
/// reach here -- the line would not have parsed -- so the character which
/// opened one closes it, unless a backslash takes it as text; see
/// [`args::unescape`].
fn squeeze(text: &str) -> String {
    let mut result = String::new();
    let mut quote: Option<char> = None;
    // Whether the character being read is behind a backslash, which is what
    // keeps an escaped quote from being read as the end of the string.
    let mut escaped = false;
    // Whether whitespace has been passed over with something already written
    // before it, so a space is owed in front of whatever comes next. Never set
    // while nothing has been written, which is what drops the indent, and
    // never spent at the end of the text, which is what drops the trailing
    // whitespace.
    let mut owed = false;

    for c in text.chars() {
        match quote {
            Some(q) => {
                result.push(c);
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None if c.is_whitespace() => owed = !result.is_empty(),
            None => {
                if owed {
                    result.push(' ');
                    owed = false;
                }
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                result.push(c);
            }
        }
    }

    result
}

/// What a command does when its line is run.
///
/// Handed the whole session, and changes it in place: the state and the view
/// state for what is shown, the model for the commands which report on the
/// events -- `fields` -- or change what is read -- `open`, `close`.
///
/// A command which fails need not undo what it did to the state or the view
/// state, which the session puts back as they were before the line; anything
/// else it must leave alone until it knows the line will run.
pub type CmdFn = fn(&mut Session, Vec<ParsedArg>) -> Result<(), UserError>;

/// What a command offers for an argument being typed: given the model and the
/// input, the arguments before it, which argument it is, and what has been
/// typed of it.
///
/// The arguments before it are there for a command whose first argument says
/// what the rest are -- `navigate spans` is finished with a span, and
/// `navigate targets` with a target.
pub type CompleteFn =
    fn(&Model, &InputSource, &[ParsedArg], usize, Option<&ParsedArg>) -> Completion;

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
    /// Whether running the command puts a frame in the session's history.
    ///
    /// A command which does not change what the session shows -- `help` and
    /// the side bars, `exit` -- is nothing to walk back to, so it is left out
    /// of the history altogether: it neither adds a frame nor moves a walk
    /// through the frames already there.
    historic: bool,
    /// The part of the session's [`State`] the command sets, for `show` and
    /// `reset`; `None` for a command which sets none of it.
    state: Option<CmdState>,
    shorthand: Shorthand,
    exec: CmdFn,
    /// Takes the model for the same reason [`CmdFn`] does: what can be typed
    /// next is sometimes a thing out of the data, such as a field name. And
    /// the input, since `close` is finished with the name of a file which is
    /// open.
    complete_arg: CompleteFn,
}

impl Command {
    /// What to run for this command.
    pub fn exec(&self) -> CmdFn {
        self.exec
    }

    /// Whether running it puts a frame in the session's history; see
    /// [`Command::historic`].
    pub fn historic(&self, args: &[ParsedArg]) -> bool {
        // On its own, `sort` only says what the order is.
        self.historic && !(self.name == "sort" && args.is_empty())
    }

    /// The part of the state the command sets; see [`Command::state`].
    pub(crate) fn state(&self) -> Option<CmdState> {
        self.state
    }

    /// The line as the history keeps it: this command under its own name,
    /// whatever spelling was typed, and the arguments after it with the
    /// whitespace between them squeezed to a single space.
    ///
    /// Two lines which do the same thing then read the same way in the
    /// history, which is a list of what the session did rather than of what
    /// was typed: `q` and `quit` are `exit`, and `sort   (time)` is
    /// `sort (time)`. The prompt's own list of lines is untouched -- up and
    /// down there walk what the user typed, spelling and spacing and all.
    pub fn canonical(&self, parsed: &ParsedCmd, input: &str) -> String {
        // A line typed as a shorthand character is written out as what the
        // character stood for: the name, and the quotes which kept the rest of
        // the line together. The text inside them is left exactly as it was --
        // squeezing the spaces out of a search term would record a line which
        // searches for something else.
        if self.named_by_shorthand(parsed) {
            let rest: String = input.chars().skip(parsed.name_position + 1).collect();
            let rest = rest.trim();
            return if rest.is_empty() {
                self.name.to_owned()
            } else {
                format!("{} {}", self.name, quote(rest, '\''))
            };
        }

        // Past the command word, which is replaced by the name: the rest of
        // the line is the arguments, wherever the word was typed in it.
        let typed = parsed.name.chars().count();
        let args: String = input
            .chars()
            .skip(parsed.name_position + typed)
            .collect::<String>();
        let args = squeeze(&args);

        if args.is_empty() {
            self.name.to_owned()
        } else {
            format!("{} {args}", self.name)
        }
    }

    /// The character which stands for this command at the front of a line,
    /// for the one kind of shorthand which has one.
    pub(crate) fn shorthand_char(&self) -> Option<char> {
        match self.shorthand {
            Shorthand::SingleQuotedArg(c) => Some(c),
            Shorthand::Abbrev | Shorthand::None => None,
        }
    }

    /// Whether a parsed line named this command by its shorthand character
    /// rather than by a word.
    ///
    /// There is no command word in such a line: the character stands for the
    /// name and for the quotes around everything after it, which is why the
    /// line is neither completed nor written back out like any other.
    fn named_by_shorthand(&self, parsed: &ParsedCmd) -> bool {
        self.shorthand_char()
            .is_some_and(|c| is_only(&parsed.name, c))
    }

    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    ///
    /// A command which has no shorthand answers to its whole name or a whole
    /// alias and to nothing shorter: `clear` throws the session away, and `cl`
    /// is a word somebody is more likely to be halfway through typing than an
    /// ask for it -- it runs `close`, which does have a shorthand. Tab still
    /// finishes `cl` into either of them; see [`Command::completion_matches`].
    fn matches(&self, typed: &str) -> bool {
        // The shorthand character is a name of its own: `` ` `` is `search`,
        // however much of the line comes after it.
        if self.shorthand_char().is_some_and(|c| is_only(typed, c)) {
            return true;
        }
        match self.shorthand {
            Shorthand::Abbrev | Shorthand::SingleQuotedArg(_) => {
                self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
            }
            Shorthand::None => self.is_named(typed),
        }
    }

    /// Whether a typed word could be finished into this command's name or one
    /// of its aliases.
    ///
    /// Tab is asking what the user might be typing rather than what the line
    /// means now, and a command with no shorthand is as much a word they may
    /// be partway through as any other: a name which cannot be run short can
    /// still be finished.
    fn completion_matches(&self, typed: &str) -> bool {
        self.shorthand_char().is_some_and(|c| is_only(typed, c))
            || self.name.starts_with(typed)
            || self.aliases.iter().any(|a| a.starts_with(typed))
    }

    /// Whether a typed word is the whole of this command's name or of one of
    /// its aliases, rather than only the start of one.
    fn is_named(&self, typed: &str) -> bool {
        self.name == typed || self.aliases.contains(&typed)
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
    pub fn completions(
        &self,
        model: &Model,
        source: &InputSource,
        parsed: &ParsedCmd,
        input: &str,
    ) -> Completion {
        // Nothing to finish in a line typed as a shorthand character: there is
        // no word to spell out, and everything after it is text the user is
        // writing rather than an argument to be guessed at.
        if self.named_by_shorthand(parsed) {
            return Completion::None;
        }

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

        let before = &parsed.args[..index];
        match (self.complete_arg)(model, source, before, index, arg) {
            Completion::None => Completion::None,
            Completion::Suggestions(s) => {
                result.extend(s.into_iter().map(|a| format!("{prefix}{a}")));
                Completion::Suggestions(result)
            }
            Completion::Placeholder(s, l) => Completion::Placeholder(format!("{prefix}{s}"), l),
        }
    }
}

/// What `show` and `reset` do with the part of the [`State`] a command sets.
///
/// Each part belongs to one command: `sort`'s `!` columns narrow the table the
/// way the filter does, but they are `sort`'s, so resetting `filter` leaves
/// them where they are.
#[derive(Clone, Copy)]
pub(crate) struct CmdState {
    /// That part of a state, as one line which says what it is.
    pub(crate) show: fn(&State) -> String,
    /// Put that part of a state back as a new session has it.
    pub(crate) reset: fn(&mut State),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Shorthand {
    Abbrev,
    None,
    SingleQuotedArg(char),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::parse::{parse, parse_for_completion};
    use crate::input::InputSource;

    #[test]
    fn every_column_reads_back_from_the_name_it_prints() {
        for column in Column::ALL {
            let name = column.to_string();
            assert_eq!(name.parse::<Column>(), Ok(column), "`{name}`");
        }
    }

    #[test]
    fn a_field_column_reads_back_from_the_name_it_prints() {
        // The one column named by what is in it, so it is not in
        // `Column::ALL` and has a round trip of its own.
        let column = Column::Field("count".to_owned());
        assert_eq!(column.to_string(), "field(count)");
        assert_eq!("field(count)".parse::<Column>(), Ok(column.clone()));
        // Any prefix of the word names the same column, and it reads back as
        // the one spelling, so a state written out and read in again is the
        // same state however it was typed.
        for typed in ["f(count)", "fi(count)", "fiel(count)"] {
            assert_eq!(typed.parse::<Column>(), Ok(column.clone()), "`{typed}`");
        }
    }

    #[test]
    fn a_field_whose_name_is_no_word_is_written_in_quotes_and_reads_back() {
        for (name, written) in [
            ("two words", "field('two words')"),
            ("a-b", "field('a-b')"),
            ("it's", "field(\"it's\")"),
            ("a..b", "field('a..b')"),
            ("otel.kind", "field(otel.kind)"),
            ("len(a)", "field('len(a)')"),
            (")", "field(')')"),
            ("", "field('')"),
        ] {
            let column = Column::Field(name.to_owned());
            assert_eq!(column.to_string(), written);
            assert_eq!(written.parse(), Ok(column.clone()));
            // And as an argument of a line, which is what a filter is written
            // out to be.
            let args = args::parse_args(written).unwrap();
            let (text, ..) = column_text(&args[0]).unwrap();
            assert_eq!(text.parse(), Ok(column));
        }
        // As a session file written before there were quotes has it.
        assert_eq!(
            "field(two words)".parse(),
            Ok(Column::Field("two words".to_owned()))
        );
    }

    #[test]
    fn a_call_which_names_no_field_column_is_no_column() {
        for name in [
            // No name between the parens is no field.
            "field()",
            // A name with a paren in it has to be in quotes.
            "field(a(b))",
            "field(a)b)",
            // A word which is no prefix of `field`, and no word at all.
            "column(count)",
            "extra(count)",
            "fields(count)",
            "(count)",
            // And the parens themselves have to be there and be closed.
            "field",
            "field(count",
            "fieldcount)",
        ] {
            assert!(name.parse::<Column>().is_err(), "`{name}`");
        }
    }

    #[test]
    fn a_name_which_is_no_column_is_reported_with_the_name() {
        assert_eq!("".parse::<Column>(), Err("no column named ``".to_owned()));
        assert_eq!(
            "threads".parse::<Column>(),
            Err("no column named `threads`".to_owned())
        );
    }

    #[test]
    fn a_name_which_is_no_column_is_shown_with_its_escapes_written_back() {
        // The name came from a line the user typed, so it can hold anything a
        // quoted argument can -- and the message goes under the carets which
        // point at it, which a newline would push out of line.
        assert_eq!(
            "a\nb".parse::<Column>(),
            Err(r"no column named `a\nb`".to_owned())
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
            let exec = lookup_cmd(typed).unwrap().exec();
            let mut session = Session::new(InputSource::None, Model::new(), None);
            exec(&mut session, Vec::new()).unwrap();
            assert!(session.view_state.terminate, "`{typed}` did not reach exit");
        }
    }

    /// What tab finds for a line which names one command, against a session
    /// which has read nothing.
    fn completion(input: &str) -> Completion {
        completion_over(&Model::new(), input)
    }

    /// The same against a model which has read something, for the candidates
    /// which come out of the data.
    fn completion_over(model: &Model, input: &str) -> Completion {
        let parsed = parse_for_completion(input).unwrap().unwrap();
        lookup_cmd_for_completion(&parsed.name)
            .unwrap_or_else(|e| panic!("`{input}` names no one command: {e}"))
            .completions(model, &InputSource::None, &parsed, input)
    }

    /// A model over one event carrying two fields.
    fn with_fields() -> Model {
        Model::from_lines([r#"{"level":"INFO","fields":{"message":"a","count":3}}"#])
    }

    /// The lines tab could put in the prompt, for the lines which have a list
    /// of them.
    fn completions(input: &str) -> Vec<String> {
        completion(input).suggestions().to_vec()
    }

    /// The line the history would keep for a line as typed.
    fn canonical(input: &str) -> String {
        let parsed = parse(input).unwrap().unwrap();
        lookup_cmd(&parsed.name)
            .unwrap_or_else(|e| panic!("`{input}` names no one command: {e}"))
            .canonical(&parsed, input)
    }

    #[test]
    fn the_history_keeps_a_line_under_the_command_s_own_name() {
        // However it was spelled: a prefix and an alias are ways of typing a
        // command, not other commands, and the history is a list of what the
        // session did.
        assert_eq!(canonical("se warn"), "search warn");
        assert_eq!(canonical("q"), "exit");
        assert_eq!(canonical("cols +time"), "columns +time");
        // A name typed in full is left as it is, arguments and all.
        assert_eq!(canonical("sort (time -level)"), "sort (time -level)");
    }

    #[test]
    fn the_history_keeps_a_line_with_its_spacing_tidied() {
        // The indent, the gaps between the arguments and anything trailing:
        // one line typed two ways is one line in the history.
        assert_eq!(canonical("  search   warn  "), "search warn");
        assert_eq!(canonical("columns\t(time   date)"), "columns (time date)");
        // A command with nothing after it keeps nothing after it, rather than
        // the space which ended the word.
        assert_eq!(canonical("exit "), "exit");
    }

    #[test]
    fn the_spacing_inside_a_quoted_string_is_left_alone() {
        // The spaces in a search term are text the user meant rather than the
        // gap between one argument and the next: squeezing them would leave a
        // line which searches for something else.
        assert_eq!(canonical("search  'one  two'  "), "search 'one  two'");
        assert_eq!(canonical("se \"a  b\""), "search \"a  b\"");
        // And a quote inside the other kind of quotes is text as well, so it
        // neither opens nor closes anything.
        assert_eq!(canonical("search \"it's  here\""), "search \"it's  here\"");
    }

    #[test]
    fn an_escaped_quote_does_not_end_the_string_it_is_in() {
        // The spacing inside the string is still left alone, which is what
        // the escape has to survive: an escaped quote is text, so the string
        // runs past it to the quote which really closes it.
        assert_eq!(
            canonical(r"search  'it\'s  here'  "),
            r"search 'it\'s  here'"
        );
        assert_eq!(canonical(r"se  'a\\'  b"), r"search 'a\\' b");
    }

    #[test]
    fn a_quoted_string_is_written_back_as_a_line_which_could_be_typed() {
        // The quote the text does not hold, for preference, so the usual case
        // reads without escapes at all.
        assert_eq!(quote("warn", '"'), r#""warn""#);
        assert_eq!(quote("warn", '\''), "'warn'");
        assert_eq!(quote("it's", '"'), r#""it's""#);
        assert_eq!(quote("it's", '\''), r#""it's""#);
        assert_eq!(quote(r#"say "hi""#, '"'), r#"'say "hi"'"#);
        // Text holding both has to escape one of them, which is the preferred
        // one since there is nothing to choose between them.
        assert_eq!(quote(r#"it's "here""#, '"'), r#""it's \"here\"""#);
        // And the characters a line cannot hold are written as escapes, so
        // what comes back is one line rather than several.
        assert_eq!(quote("a\nb", '\''), r"'a\nb'");
        assert_eq!(quote("a\tb", '\''), r"'a\tb'");
        assert_eq!(quote(r"a\b", '\''), r"'a\\b'");
    }

    #[test]
    fn what_is_written_as_a_quoted_string_reads_back_as_itself() {
        // The two halves of the same rule, which is what makes the history
        // and the status bar lines to type again rather than only to read.
        for text in [
            "warn",
            "one  two",
            "it's",
            r#"say "hi""#,
            r#"it's "here""#,
            "a\nb",
            "a\tb",
            r"a\b",
            r"\",
            "f(a b)",
            "",
        ] {
            for preferred in ['\'', '"'] {
                let written = quote(text, preferred);
                let args = args::parse_args(&written)
                    .unwrap_or_else(|e| panic!("`{written}` did not parse: {e}"));
                let [
                    ParsedArg {
                        kind: ParsedArgKind::Atom(atom),
                        ..
                    },
                ] = args.as_slice()
                else {
                    panic!("`{written}` is not one atom: {args:?}");
                };
                assert!(atom.quoted, "`{written}`");
                assert_eq!(atom.text, text, "`{written}`");
            }
        }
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
    fn a_column_typed_without_a_sign_is_offered_with_each_sign() {
        // Rather than having the typed word replaced by a bare `+`, which
        // threw away what the user had typed.
        assert_eq!(
            completions("columns ti"),
            ["columns ti", "columns +time ", "columns -time "]
        );
        // The keywords as well, for a word which starts one.
        assert!(completions("columns e").contains(&"columns eq ".to_owned()));
    }

    #[test]
    fn the_rest_of_an_equivalence_is_completed_with_field_names() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"a","count":3,"req.id":1}}"#,
        ]);
        let offered = |line| completion_over(&model, line).suggestions().to_vec();
        assert_eq!(
            offered("columns eq co"),
            ["columns eq co", "columns eq count "]
        );
        assert_eq!(
            offered("columns eq count "),
            ["columns eq count ", "columns eq count == "]
        );
        assert_eq!(
            offered("columns eq count == co"),
            ["columns eq count == co", "columns eq count == count "]
        );
        // A struct is what is in front of a dot, so only a dotted field has one.
        assert_eq!(offered("columns pr "), ["columns pr ", "columns pr req "]);
    }

    #[test]
    fn a_lone_sort_column_is_followed_by_the_bang() {
        assert_eq!(completions("sort time "), ["sort time ", "sort time !"]);
        assert_eq!(completion("sort time ! "), Completion::None);
        assert_eq!(completion("sort (time) "), Completion::None);
    }

    #[test]
    fn a_search_term_is_followed_by_with_context_but_a_highlight_is_not() {
        assert_eq!(
            completions("search db "),
            ["search db ", "search db with-context "]
        );
        assert_eq!(completion("highlight db "), Completion::None);
    }

    #[test]
    fn show_offers_only_the_commands_with_state_to_show() {
        // `help` and `history` start with `h` as well, and have none.
        assert_eq!(completions("show h"), ["show h", "show highlight "]);
        // `reset` closes a command's side bar, so it offers every command.
        assert!(completions("reset h").contains(&"reset help ".to_owned()));
    }

    #[test]
    fn fields_offers_by_and_what_follows_it() {
        assert_eq!(completions("fields b"), ["fields b", "fields by "]);
        assert_eq!(
            completions("fields by "),
            [
                "fields by ",
                "fields by event ",
                "fields by span ",
                "fields by current "
            ]
        );
        // Only once: a second `by` is an error.
        assert_eq!(completion("fields by event b"), Completion::None);
    }

    #[test]
    fn a_filter_is_completed_with_its_joins_and_columns() {
        assert_eq!(completions("filter &"), ["filter &", "filter &= "]);
        // The predicate's placeholder after a join, as in an empty line.
        assert_eq!(
            completion("filter &= "),
            Completion::Placeholder("filter &= <PREDICATE>".to_owned(), 11)
        );
        assert_eq!(completions("filter le"), ["filter le", "filter level "]);
        assert_eq!(
            completions("filter level >= 3 & ti"),
            ["filter level >= 3 & ti", "filter level >= 3 & time "]
        );
        assert_eq!(
            completion_over(&with_fields(), "filter f(co").suggestions(),
            ["filter f(co", "filter field(count) "]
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
    fn a_field_column_is_completed_from_the_fields_which_have_been_read() {
        // The whole call is one argument, so the candidate replaces the whole
        // of it, sign and all -- and the word in front of the parens is
        // written out in full whichever prefix of it was typed.
        let model = with_fields();
        assert_eq!(
            completion_over(&model, "columns +f(co")
                .suggestions()
                .to_vec(),
            ["columns +f(co", "columns +field(count) "]
        );
        assert_eq!(
            completion_over(&model, "sort -field(")
                .suggestions()
                .to_vec(),
            [
                "sort -field(",
                "sort -field(count) ",
                "sort -field(message) "
            ]
        );
        // Inside a group the names already in it are kept in front of it, the
        // way they are in front of a word.
        assert_eq!(
            completion_over(&model, "columns (time f(co")
                .suggestions()
                .to_vec(),
            ["columns (time f(co", "columns (time field(count) "]
        );
        // A model which has read nothing has no field to offer, which is
        // nothing rather than an empty list.
        assert_eq!(completion("columns +f(co"), Completion::None);
    }

    #[test]
    fn a_group_in_the_finished_part_of_a_set_is_kept_in_front_of_the_next_name() {
        // A group is no column, but it names some, so a set holding one is
        // still a set whose next name can be finished.
        assert_eq!(
            completion_over(&cmds::grouped_model(), "columns (group(load) ti")
                .suggestions()
                .to_vec(),
            ["columns (group(load) ti", "columns (group(load) time "]
        );
    }

    #[test]
    fn a_half_typed_column_name_could_be_the_start_of_a_field_call() {
        // `f` begins `field(` as much as it begins `filename`, so a word
        // which could be either is offered as both. The parens are not
        // followed by a space: what comes next is the field name.
        let offered = completions("columns +f");
        assert!(
            offered.contains(&"columns +filename ".to_owned()),
            "{offered:?}"
        );
        assert!(
            offered.contains(&"columns +field(".to_owned()),
            "{offered:?}"
        );
        // The sign is carried along, and `sort` reads one on a name in a
        // group as well.
        let offered = completions("sort (time -f");
        assert!(
            offered.contains(&"sort (time -field(".to_owned()),
            "{offered:?}"
        );
        // A word which begins neither is offered as neither.
        assert!(
            !completions("columns +ti")
                .iter()
                .any(|c| c.contains("field("))
        );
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
        // From `co` on: `c` is the start of `close` too, and a word which
        // reaches two commands is ambiguous however it is spelled.
        for typed in ["co", "col", "cols", "columns"] {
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
        assert_eq!(completions("co"), ["co", "columns "]);
        // The alias once it is no longer a prefix of the name is finished as
        // itself, as `quit` is, and the finished alias moves on to arguments
        // rather than being spelled out as the name.
        assert_eq!(
            completions("cols"),
            ["cols", "cols +", "cols -", "cols (", "cols eq ", "cols pr "]
        );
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
        let Err(error) = lookup_cmd("zzz") else {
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
        let Err(error) = lookup_cmd("zzz") else {
            panic!("`zzz` names no command");
        };
        assert_eq!(error.message(), "no command matches `zzz`");
    }

    #[test]
    fn a_word_which_spells_a_whole_alias_is_not_ambiguous() {
        // `h` is an alias of `help` and the start of `history`, so a prefix
        // match alone would find two commands; the word is one of them spelled
        // out in full, which is as clear as a name gets.
        assert_eq!(lookup_cmd("h").unwrap().name, "help");
        // More of the longer name still reaches the longer name. Not `hi`,
        // which `highlight` starts as well -- the rule is about a word being
        // spelled out, and `hi` is the whole of nothing.
        for typed in ["his", "history"] {
            assert_eq!(lookup_cmd(typed).unwrap().name, "history", "`{typed}`");
        }
        // The rule is about the whole word, not about the shorter command
        // winning: `he` spells neither name, and here it is only `help` that
        // it starts.
        assert_eq!(lookup_cmd("he").unwrap().name, "help");
    }

    #[test]
    fn a_shorthand_character_names_its_command_on_its_own() {
        // The character is a name: `` ` `` is `search`, and the rest of the
        // line is the term rather than more of the name.
        assert_eq!(lookup_cmd("`").unwrap().name, "search");
        assert_eq!(lookup_cmd_for_completion("`").unwrap().name, "search");
    }

    #[test]
    fn a_shorthand_line_is_kept_as_the_command_and_a_quoted_argument() {
        // What the character stood for, written out: the history is a list of
        // what the session did, and what this line did was search.
        assert_eq!(canonical("`foo bar"), "search 'foo bar'");
        assert_eq!(canonical("  `foo bar  "), "search 'foo bar'");
        // The text inside the quotes is left exactly as it was: squeezing the
        // spaces out of a term would record a line which searches for
        // something else.
        assert_eq!(canonical("`a  b"), "search 'a  b'");
        // A term with a quote in it is written with the other kind, which
        // needs no escape.
        assert_eq!(canonical("`it's here"), "search \"it's here\"");
        // Nothing after the character is the command alone, which is how a
        // search is dropped.
        assert_eq!(canonical("`"), "search");
    }

    #[test]
    fn a_shorthand_line_has_nothing_to_complete() {
        // There is no word to spell out, and what follows the character is the
        // user's own text rather than an argument to be guessed at.
        assert_eq!(completion("`foo"), Completion::None);
        assert_eq!(completion("`"), Completion::None);
    }

    #[test]
    fn no_two_commands_share_a_shorthand_character() {
        // The character is matched before anything else, so one shared by two
        // commands would make the second unreachable by it -- and a character
        // which could start a name would take lines away from that name.
        let chars = || COMMANDS.iter().filter_map(Command::shorthand_char);
        for (i, c) in chars().enumerate() {
            assert!(!chars().take(i).any(|other| other == c), "duplicate `{c}`");
            assert!(!c.is_alphanumeric(), "`{c}` could start a name");
            assert!(!c.is_whitespace(), "`{c}` is not a character to type");
        }
    }

    #[test]
    fn a_command_with_no_shorthand_is_only_run_by_its_whole_name() {
        // `clear` throws the session's state away, so a word which is only the
        // start of it is not an ask for it: `cl` and `cle` are words a user is
        // more likely to be in the middle of typing.
        assert_eq!(lookup_cmd("clear").unwrap().name, "clear");
        // `cl` starts `close` as well, which does run short, so it is not
        // ambiguous -- it reaches the one command which answers to it.
        assert_eq!(lookup_cmd("cl").unwrap().name, "close");
        // And `cle` reaches nothing at all, since `close` does not start with
        // it: a word which names no command is a word to finish, not a guess
        // to make.
        let Err(error) = lookup_cmd("cle") else {
            panic!("`cle` is only the start of `clear`");
        };
        assert_eq!(error.message(), "no command matches `cle`");
    }

    #[test]
    fn a_command_with_no_shorthand_is_still_completed_from_a_prefix() {
        // Tab asks what the user might be typing rather than what the line
        // means now, so a name which cannot be run short is still finished.
        assert_eq!(completions("cle"), ["cle", "clear "]);
        assert_eq!(completions("clea"), ["clea", "clear "]);
        // `cl` could become either of them, which is the same answer tab gives
        // for any word two commands start with.
        let Err(UserError::InputError(e)) = lookup_cmd_for_completion("cl") else {
            panic!("`cl` is the start of two commands");
        };
        let suggestions = e.suggestion_line().expect("the commands it could be");
        assert!(suggestions.contains("clear"), "{suggestions}");
        assert!(suggestions.contains("close"), "{suggestions}");
    }

    #[test]
    fn a_whole_alias_is_still_completed_to_the_longer_names_it_starts() {
        // Running `h` is settled -- it is `help` -- but a user pressing tab is
        // asking what they might be typing, and `history` is still one of the
        // answers. Which is why completion looks the word up its own way.
        let Err(UserError::InputError(e)) = lookup_cmd_for_completion("h") else {
            panic!("`h` is the start of more than one command");
        };
        let suggestions = e.suggestion_line().expect("the commands it could be");
        assert!(suggestions.contains("help"), "{suggestions}");
        assert!(suggestions.contains("history"), "{suggestions}");
    }

    #[test]
    fn a_word_which_names_several_commands_lists_them() {
        // The empty name is a prefix of every command, so it is ambiguous
        // between all of them. It cannot be typed -- `parse` gives back
        // nothing for a blank line -- so the word is given here rather than
        // parsed.
        let Err(error) = lookup_cmd("") else {
            panic!("the empty name matches every command");
        };
        // The names are suggestions now rather than part of the message, so
        // it is the line of suggestions which has to name every one of them.
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        let suggestions = e.suggestion_line().expect("the commands it could be");
        for command in COMMANDS.iter().filter(|c| c.shorthand == Shorthand::Abbrev) {
            assert!(suggestions.contains(command.name), "{suggestions}");
        }
        // Not the ones which answer only to their whole name: the word does
        // not reach them, so they are not what it could have been.
        assert!(!suggestions.contains("clear"), "{suggestions}");
    }
}
