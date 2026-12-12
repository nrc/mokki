use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use crate::{
    InputError, UserError,
    cmd::{
        Column, Command, FIELD_CALL, GROUP_CALL,
        args::{Atom, ParsedArg, ParsedArgKind, is_word},
        column_text, lookup_cmd, parse_group, quote,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Key, Scroll, Session, SidebarController, SidebarOverflow, View},
};

/// The list of columns at the foot of the help of every command which takes a
/// column name, as a literal so that `concat!` can put it there.
macro_rules! available_columns {
    () => {
        "Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
  - `filename`
  - `line`
  - `thread_name`
  - `thread_id`
  - `location` - `filename:line`
  - `thread` - `thread_name` or `thread_id`.
  - `field(NAME)` - a field called `NAME`.
  - `group(ID)` - the fields of a group of events, see `fields by event`."
    };
}

mod clear;
mod close;
mod column_tree;
mod columns;
mod detail;
mod exit;
mod fields;
mod filter;
mod group;
mod help;
mod highlight;
mod history;
mod navigate;
mod open;
mod refresh;
mod reset;
mod run;
mod search;
mod show;
mod sort;
mod squash;
mod stdout;
mod view;

#[rustfmt::skip]
pub const COMMANDS: [Command; 22] = [
    Command::help(),
    Command::exit(),

    Command::filter(),
    Command::search(),
    Command::highlight(),
    Command::sort(),
    Command::columns(),
    Command::fields(),
    Command::detail(),
    Command::squash(),
    Command::group(),
    Command::view(),

    Command::navigate(),

    Command::history(),
    Command::clear(),
    Command::show(),
    Command::reset(),

    Command::open(),
    Command::close(),
    Command::refresh(),
    Command::run(),
    Command::stdout(),
];

/// Where the help message puts a blank line: after the command each `true` sits
/// under, to break the list into the groups the commands fall into.
#[rustfmt::skip]
pub const CMD_HELP_BREAKS: [bool; 22] = [
    false, true,
    false, false, false, false, false, false, false, false, false, true,
    true,
    false, false, false, true,
    false, false, false, false, false,
];

/// A side bar which is a page of text to read: the help.
///
/// It does not take the focus as it opens -- most often it is being read to
/// find out what to type next, so the keys stay with the command input, and
/// the scroll keys reach it after a ctrl-tab. How far each of them moves it is
/// the view's to say: only the view knows how much of the text is on screen.
pub struct TextSidebar {
    command: &'static str,
    title: String,
    text: String,
    /// How far a wrapped line's continuations are indented.
    indent: usize,
    bold: Vec<(usize, Range<usize>)>,
}

impl TextSidebar {
    pub(super) fn new(command: &'static str, title: String, text: String) -> TextSidebar {
        TextSidebar {
            command,
            title,
            text,
            indent: SidebarOverflow::INDENT,
            bold: Vec::new(),
        }
    }

    /// Indent a wrapped line's continuations by `indent` columns rather than
    /// the usual amount.
    pub(super) fn with_indent(self, indent: usize) -> TextSidebar {
        TextSidebar { indent, ..self }
    }

    /// Draw these parts of the text in bold; see [`SidebarController::bold`].
    pub(super) fn with_bold(self, bold: Vec<(usize, Range<usize>)>) -> TextSidebar {
        TextSidebar { bold, ..self }
    }
}

impl SidebarController for TextSidebar {
    fn command(&self) -> &'static str {
        self.command
    }

    fn title(&self) -> String {
        self.title.clone()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Wrap {
            indent: self.indent,
        }
    }

    fn bold(&self) -> Vec<(usize, Range<usize>)> {
        self.bold.clone()
    }

    fn on_press(&mut self, key: Key, _session: &mut Session, view: &dyn View) {
        scroll_page(key, view);
    }
}

/// Move a side bar which is a page to read by the key pressed on it, for
/// [`TextSidebar`] and the side bar `show` opens.
fn scroll_page(key: Key, view: &dyn View) {
    // Everything else is nothing to do with reading a page: the keys which
    // run commands are the command input's, and the user is one esc away from
    // them.
    if let Some(by) = Scroll::from_key(key) {
        view.scroll_sidebar(by);
    }
}

/// What is drawn for something known by `name` and `id`, and the characters
/// of it in bold: the name, with the id in bold where it is the start of the
/// name, or else with the id in bold in brackets after it. For `fields`' groups
/// and `navigate`'s spans.
fn id_label(name: String, id: String, id_is_prefix: bool) -> (String, Range<usize>) {
    let width = id.chars().count();
    if id_is_prefix {
        return (name, 0..width);
    }
    let at = name.chars().count() + 2;
    (format!("{name} [{id}]"), at..at + width)
}

/// What is listed in place of the message of an event which has none.
const NO_MESSAGE: &str = "<no message>";

/// What a side bar about the main panel's selection says when there is none.
const NOTHING_SELECTED: &str = "Nothing selected: select a span or an event in the main panel.";

/// The word `show` and `reset` read as every command there is, and `close` as
/// every file -- unquoted, and the whole of the line: `close 'all'` closes a
/// file called `all`.
const ALL: &str = "all";

/// What `show` and `reset` are asked about.
enum StateOf<'a> {
    /// `all`, or nothing at all to `show`.
    All,
    Command(&'a Command),
}

/// The command an argument of `show` or `reset` names, the way the command
/// word of a line names one -- by a prefix, or an alias -- or `all`.
fn state_of(arg: &ParsedArg) -> Result<StateOf<'_>, UserError> {
    match &arg.kind {
        ParsedArgKind::Atom(a) if a.text == ALL => Ok(StateOf::All),
        // The lookup counts from the start of the word it is given, so what it
        // says is moved along to where the word was typed.
        ParsedArgKind::Atom(a) => lookup_cmd(&a.text)
            .map(StateOf::Command)
            .map_err(|e| e.shift(a.position as usize)),
        _ => Err(arg.error(format!("Expected a command name: found {arg}"))),
    }
}

/// The one of `words` which `typed` -- the text of `arg` -- names, by a prefix
/// the way a command word names a command: a word which is the whole of one of
/// them names that one however many longer words start with it, so `thread`
/// is not ambiguous for being the start of `thread_id` too.
///
/// `expected` is what the argument should have been, for the error when it
/// names none of them.
fn by_prefix<T: Clone>(
    arg: &ParsedArg,
    typed: &str,
    words: &[(impl AsRef<str>, T)],
    expected: &str,
) -> Result<T, UserError> {
    if let Some((_, value)) = words.iter().find(|(w, _)| w.as_ref() == typed) {
        return Ok(value.clone());
    }
    let matched: Vec<_> = words
        .iter()
        .filter(|(w, _)| w.as_ref().starts_with(typed))
        .collect();
    let (message, label, matched) = match matched.as_slice() {
        [(_, value)] => return Ok(value.clone()),
        [] => (
            format!("Expected {expected}: found `{typed}`"),
            "expected one of",
            words.iter().collect(),
        ),
        _ => (
            format!("`{typed}` is ambiguous"),
            "could be any of",
            matched,
        ),
    };
    let suggestions = matched.iter().map(|(w, _)| w.as_ref().to_owned()).collect();
    Err(arg.error(message).suggesting(label, suggestions))
}

/// The names an argument which names a command could be finished as, for
/// `help`, `show` and `reset`, with `extra` -- the other words the argument
/// can be -- offered after them. With `stateful`, only the commands which set
/// some of the state, which are all `show` has anything to say about.
fn complete_command_name(
    index: usize,
    arg: Option<&ParsedArg>,
    extra: &[&str],
    stateful: bool,
) -> Completion {
    if index > 0 {
        return Completion::None;
    }

    let Some(arg) = typed_word(arg) else {
        return Completion::None;
    };

    // A finished name is followed by a space: the word is done, and whatever
    // the user types next is the next thing rather than more of it.
    //
    // The words come from the commands themselves, so a word which starts both
    // a name and one of that command's aliases is offered once, as the name --
    // the argument names a command, and both spellings reach the same one.
    COMMANDS
        .iter()
        .filter(|c| !stateful || c.state.is_some())
        .flat_map(|c| c.completion_names(arg))
        .chain(extra.iter().copied().filter(|w| w.starts_with(arg)))
        .map(|c| format!("{c} "))
        .collect::<Vec<_>>()
        .into()
}

/// What an argument being completed has typed of a word: nothing, for an
/// argument not yet started, or `None` for one which is no word -- quoted, or
/// no atom -- and so nothing a word could finish.
fn typed_word(arg: Option<&ParsedArg>) -> Option<&str> {
    match arg {
        None => Some(""),
        Some(arg) => arg.unquoted(),
    }
}

/// The completion for an argument which is one of a fixed list of `words`:
/// those `typed` is the start of, each followed by a space, since the word is
/// finished and what comes next is the next thing rather than more of it.
fn complete_word(
    typed: Option<&str>,
    words: impl IntoIterator<Item = impl AsRef<str>>,
) -> Completion {
    let Some(typed) = typed else {
        return Completion::None;
    };
    words
        .into_iter()
        .filter(|w| w.as_ref().starts_with(typed))
        .map(|w| format!("{} ", w.as_ref()))
        .collect::<Vec<_>>()
        .into()
}

/// A session with nothing read into it and nothing shown, for a command's
/// tests to run it in.
#[cfg(test)]
fn session() -> Session {
    Session::new(InputSource::None, Model::new(), None)
}

/// A model whose events `fields by event` groups as `bare`, which carries
/// nothing but a message; `foo.1`, with `x`; `foo.2`, with `a` and `y`;
/// `load`, with `path` and `size`; and `.1`, with no message and `z`.
#[cfg(test)]
pub(crate) fn grouped_model() -> Model {
    Model::from_lines([
        r#"{"level":"INFO","fields":{"message":"load ok","size":1,"path":"/a"}}"#,
        r#"{"level":"INFO","fields":{"message":"foo one","x":1}}"#,
        r#"{"level":"INFO","fields":{"message":"foo two","y":1,"a":2}}"#,
        r#"{"level":"INFO","fields":{"message":"bare"}}"#,
        r#"{"level":"INFO","fields":{"z":1}}"#,
    ])
}

/// Run `command` in `session` with the arguments a typed line would have
/// carried it.
#[cfg(test)]
fn exec(session: &mut Session, command: &Command, args: &str) -> Result<(), UserError> {
    let args = crate::cmd::args::parse_args(args).expect("the arguments parse");
    (command.exec)(session, args)?;
    // As `handle_input` does after every line, which is what fills in a side
    // bar a command has just opened.
    session.refresh_sidebar(&crate::session::Blind::default());
    Ok(())
}

/// Run `command` in a fresh [`session`]: the session it leaves behind.
#[cfg(test)]
fn exec_args(command: &Command, args: &str) -> Result<Session, UserError> {
    let mut session = session();
    exec(&mut session, command, args)?;
    Ok(session)
}

/// Fail on the first argument given to a command which takes none.
fn no_args(args: &[ParsedArg]) -> Result<(), UserError> {
    match args.first() {
        Some(arg) => Err(arg.unexpected()),
        None => Ok(()),
    }
}

fn no_args_complete(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    _index: usize,
    _arg: Option<&ParsedArg>,
) -> Completion {
    Completion::None
}

/// The completion for a command whose one argument is a piece of text rather
/// than a name to pick from: `search`'s term, `fields`'s filter, `filter`'s
/// predicate, `history`'s frame.
///
/// There is no list of them to offer, so what comes back is the shape of what
/// belongs there -- and only while that place is still empty, since a
/// placeholder stands in for an argument rather than finishing one, and a
/// second argument is one none of these commands takes.
///
/// The length is counted here rather than passed alongside the text, since it
/// is the text's own: a caller which got the two out of step would leave the
/// cursor somewhere in the middle of the placeholder.
fn placeholder_arg(index: usize, arg: Option<&ParsedArg>, placeholder: &str) -> Completion {
    if index > 0 || arg.is_some() {
        Completion::None
    } else {
        Completion::Placeholder(placeholder.to_owned(), placeholder.chars().count())
    }
}

/// Candidates for a group of column names which is still being typed, as both
/// `columns` and `sort` take one.
///
/// A group only reaches here while its `(` is still open, since that is what a
/// half-typed group looks like. The whole group is what gets replaced -- the
/// `(` was typed as part of the argument -- so the names already in it are
/// written back in front of each candidate, with the last of them taken as the
/// word being finished.
///
/// `candidates` is what that word could be finished as, `field(` included,
/// which is where the two commands differ: `sort` reads a `+` or `-` in front
/// of a name and `columns` does not.
///
/// Anything but a plain word in the group is nothing this can complete: a
/// quoted string or a pair names no column, and guessing at one would replace
/// what the user typed with something else.
fn complete_column_group(
    model: &Model,
    group: &[ParsedArg],
    candidates: impl Fn(&str) -> Vec<String>,
) -> Completion {
    // The last name in the group is the one being finished, unless it is
    // finished already -- `(time ` is a group waiting for a second name, not
    // one with `time` still being typed -- in which case a new name is being
    // started and every name in the group is kept in front of it. `(` with
    // nothing after it at all is the same case with nothing to keep.
    let (last, done) = match group.split_last() {
        Some((last, rest)) if !last.closed => (Some(last), rest),
        Some(_) => (None, group),
        None => (None, &[][..]),
    };

    let mut prefix = "(".to_owned();
    for arg in done {
        let Some(text) = finished_column_text(arg) else {
            return Completion::None;
        };
        prefix.push_str(&text);
        prefix.push(' ');
    }

    // What the last name could be finished as: a word is finished as a word
    // -- or as the start of a call, since `f` begins `field(` as much as it
    // begins `filename` -- and a call as a call, `(time f(co` being a field
    // name half typed.
    let finishing = match last.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => candidates(&a.text),
        Some(ParsedArgKind::Call(name, args)) => complete_field_call(model, name, args),
        // A quoted name is text rather than a column, as a quoted name in the
        // finished part of the group is.
        Some(_) => return Completion::None,
        None => {
            let mut names = candidates("");
            // With nothing half-typed inside it, the group is one which could
            // be finished here rather than carried on, so closing it is as
            // much a way of going on as another name is. It is not offered
            // after a name which is still being typed, since that name would
            // be thrown away.
            names.push(")".to_owned());
            names
        }
    };

    finishing
        .into_iter()
        .map(|c| format!("{prefix}{c}"))
        .collect::<Vec<_>>()
        .into()
}

/// The text of a column name which is finished, for putting back in front of
/// the one being typed. `None` for anything which names no column: a quoted
/// string or a pair, and a call which is no field column.
fn finished_column_text(arg: &ParsedArg) -> Option<String> {
    match &arg.kind {
        ParsedArgKind::Atom(a) if !a.quoted => Some(a.text.clone()),
        ParsedArgKind::Call(..) => {
            let (text, ..) = column_text(arg)?;
            if parse_group(&text).is_none() {
                text.parse::<Column>().ok()?;
            }
            Some(text)
        }
        _ => None,
    }
}

/// The column names a word could be finished as, with its sign carried along:
/// `-me` is finished as `-message`, since the sign is part of what was typed
/// and a candidate replaces the whole of it.
///
/// Each name ends in a space: it is finished, so what the user types next is
/// the next thing rather than more of this one. A field column is named by a
/// call rather than by a word, so what is offered for one is the start of the
/// call, `field(`, with no space: what comes next is the field name. A group
/// of fields is the same, with `group(`.
fn column_candidates(typed: &str) -> Vec<String> {
    let (sign, name) = split_sign(typed);
    Column::ALL
        .iter()
        .map(ToString::to_string)
        .filter(|c| c.starts_with(name))
        .map(|c| format!("{sign}{c} "))
        .chain(
            [FIELD_CALL, GROUP_CALL]
                .into_iter()
                .filter(|call| call.starts_with(name))
                .map(|call| format!("{sign}{call}(")),
        )
        .collect()
}

/// A column name's `+` or `-`, if it has one, and the rest of it.
fn split_sign(text: &str) -> (&str, &str) {
    match text.starts_with(['+', '-']) {
        true => text.split_at(1),
        false => ("", text),
    }
}

/// What the name of a column names: the column, or with `group(id)`, the
/// fields of that group of events.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Named {
    Column(Column),
    /// The id as it was typed, and the group's fields as columns, in
    /// alphabetical order -- never none of them.
    Group(String, Vec<Column>),
}

impl Named {
    /// Every column named, one for a column and the fields for a group.
    pub(crate) fn columns(&self) -> &[Column] {
        match self {
            Named::Column(column) => std::slice::from_ref(column),
            Named::Group(_, columns) => columns,
        }
    }
}

/// Read `name` as a column or as a group of fields; see [`Named`].
///
/// A group is read into its fields here, against the events read so far,
/// rather than kept as a group: what the line asked for is the fields the
/// group had when it was typed, whatever events arrive after it.
pub(crate) fn read_columns(name: &str, model: &Model) -> Result<Named, String> {
    match parse_group(name) {
        Some(id) => {
            let fields = fields::group_fields(model, &id)?;
            Ok(Named::Group(
                id,
                fields
                    .into_iter()
                    .map(|f| Column::Field(f.to_owned()))
                    .collect(),
            ))
        }
        None => name.parse().map(Named::Column),
    }
}

/// One column name, or a group of fields, with the span it was typed over kept
/// on the error so it can be pointed at. [`read_columns`] knows the name and
/// nothing about where it came from, so the span is added here.
///
/// The span is passed in rather than measured off the name: the name is the
/// column as it reads, which is not always the text the user typed -- a call
/// is written back out with its spacing and its quotes gone.
fn parse_columns(
    model: &Model,
    name: &str,
    position: usize,
    width: usize,
) -> Result<Named, UserError> {
    read_columns(name, model).map_err(|s| InputError::new(position, width.max(1), s).into())
}

/// A column name or a group of fields with a `+` or `-` in front of it or
/// not, and the sign.
///
/// An error about the name points past the sign, which is one character of
/// the argument and no part of the name.
fn parse_signed_columns<'a>(
    model: &Model,
    text: &'a str,
    position: usize,
    width: usize,
) -> Result<(&'a str, Named), UserError> {
    let (sign, name) = split_sign(text);
    let skip = sign.len();
    let named = parse_columns(model, name, position + skip, width.saturating_sub(skip))?;
    Ok((sign, named))
}

/// The field columns a half-typed call could be finished as: `f(co` could be
/// `field(count)`.
///
/// The word in front of the parens is written out in full, since a prefix of
/// it is a way of typing the call rather than another spelling of it, and a
/// sign in front of that is carried along as it is on a word.
///
/// A call of `group` is finished the same way, with the ids of the groups of
/// events: `g(fo` could be `group(foo.1)`.
fn complete_field_call(model: &Model, name: &Atom, args: &[ParsedArg]) -> Vec<String> {
    if name.quoted {
        return Vec::new();
    }
    let (sign, word) = split_sign(&name.text);
    // A field name is written the way it has to be typed, and an id as it
    // is: letters and digits and a dot, which starts an atom when a digit
    // follows it, so `.1` needs no quotes.
    let (call, names): (_, Vec<(String, String)>) = match word {
        "" => return Vec::new(),
        _ if FIELD_CALL.starts_with(word) => (
            FIELD_CALL,
            model
                .field_names()
                .iter()
                .filter_map(|f| Some((f.clone(), writable(f)?)))
                .collect(),
        ),
        _ if GROUP_CALL.starts_with(word) => (
            GROUP_CALL,
            fields::group_ids(model)
                .into_iter()
                .map(|id| (id.clone(), id))
                .collect(),
        ),
        _ => return Vec::new(),
    };

    // One name goes between the parens, so anything else in there is no call
    // this can finish.
    let typed = match args {
        [] => "",
        [
            ParsedArg {
                kind: ParsedArgKind::Atom(a),
                ..
            },
        ] if !a.quoted => a.text.as_str(),
        _ => return Vec::new(),
    };

    names
        .iter()
        .filter(|(name, _)| name.starts_with(typed))
        .map(|(_, written)| format!("{sign}{call}({written}) "))
        .collect()
}

/// A field name as it has to be typed to name a column, or `None` for a name
/// which cannot be written at all: a paren could not be read back out of what
/// `Column` prints.
fn writable(field: &str) -> Option<String> {
    (!field.contains(['(', ')'])).then(|| typed(field))
}

/// Whether `text` reads back as itself typed without quotes: a word, which `.`
/// carries on but does not start.
fn is_bare(text: &str) -> bool {
    // Two dots are a range.
    text.starts_with(is_word)
        && text.chars().all(|c| is_word(c) || c == '.')
        && !text.contains("..")
}

/// Text as it has to be typed to be one argument holding exactly it: bare when
/// it is a plain word, and quoted when it holds anything else.
pub(super) fn typed(text: &str) -> String {
    match is_bare(text) {
        true => text.to_owned(),
        false => quote(text, '\''),
    }
}

/// The same for a target, which is bare as words joined by `::` too: a module
/// path, which reads back as the same text.
fn typed_target(target: &str) -> String {
    match target.split("::").all(is_bare) {
        true => target.to_owned(),
        false => quote(target, '\''),
    }
}

/// The files a line names, for `open` and `close`: every argument is one, and
/// there has to be at least one of them.
///
/// Quoted or not, since a path with anything but a word in it -- a `/` above
/// all -- has to be quoted to be typed at all.
fn file_args(args: &[ParsedArg], verb: &str) -> Result<Vec<PathBuf>, UserError> {
    if args.is_empty() {
        return Err(UserError::Other(format!(
            "Expected one or more files to {verb}"
        )));
    }

    args.iter()
        .map(|arg| match &arg.kind {
            ParsedArgKind::Atom(a) if !a.text.is_empty() => Ok(PathBuf::from(&a.text)),
            // Said without the argument: a group or a pair prints as what it
            // is made of, which is no help to someone who typed a path.
            _ => Err(UserError::Other(format!(
                "Expected the name of a file to {verb}"
            ))),
        })
        .collect()
}

/// Whether two paths name the same file: spelled the same, or leading to the
/// same place -- `a.log` and `./a.log` are one file, and opening it twice
/// would show every event in it twice.
///
/// A file which is not there cannot be followed anywhere, so it is only ever
/// the same as a path spelled like it: a file which has been deleted since it
/// was opened is still closed by the name it was opened under.
fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// A path as it has to be typed to be one argument; see [`typed`].
fn typed_path(path: &Path) -> String {
    let text = path.display().to_string();
    // `all` is a word `close` reads as every file, so a file of that name has
    // to be quoted to be told apart from it.
    match text == ALL {
        true => quote(&text, '\''),
        false => typed(&text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;

    /// A model over one event carrying three fields, two of which share a
    /// first letter.
    fn model() -> Model {
        Model::from_lines([r#"{"level":"INFO","fields":{"message":"a","count":3,"cached":true}}"#])
    }

    /// The field columns a half-typed call could be finished as.
    fn finished(model: &Model, input: &str) -> Vec<String> {
        // A call being typed is an unclosed paren, which is the error the
        // recovered argument is carried on.
        let arg = match parse_args(input) {
            Err(UserError::UnclosedParen(_, arg)) => arg,
            other => panic!("`{input}` is not a call being typed: {other:?}"),
        };
        let ParsedArgKind::Call(name, args) = &arg.kind else {
            panic!("`{input}` is not a call");
        };
        complete_field_call(model, &name.clone(), args)
    }

    #[test]
    fn a_half_typed_call_is_finished_with_the_field_names() {
        let model = model();
        assert_eq!(finished(&model, "field(co"), ["field(count) "]);
        // The word in front of the parens is written out in full: a prefix is
        // a way of typing the call rather than another spelling of it.
        assert_eq!(finished(&model, "f(co"), ["field(count) "]);
        assert_eq!(finished(&model, "fiel(co"), ["field(count) "]);
        // Nothing typed inside it yet offers every field there is.
        assert_eq!(
            finished(&model, "f("),
            ["field(cached) ", "field(count) ", "field(message) "]
        );
        // A sign is part of what was typed, so it is carried along.
        assert_eq!(
            finished(&model, "-f(c"),
            ["-field(cached) ", "-field(count) "]
        );
        assert_eq!(finished(&model, "+f(co"), ["+field(count) "]);
    }

    #[test]
    fn a_call_which_could_not_be_a_field_column_finishes_as_nothing() {
        let model = model();
        // A word which is no prefix of `field`, and a sign with no word.
        assert!(finished(&model, "g(co").is_empty());
        assert!(finished(&model, "fields(co").is_empty());
        assert!(finished(&model, "-(co").is_empty());
        // One name goes between the parens, so two is no call to finish.
        assert!(finished(&model, "f(a b").is_empty());
        // A quoted name inside it is text rather than the name of a field.
        assert!(finished(&model, "f('co'").is_empty());
        // And a field nothing is called has nothing to offer.
        assert!(finished(&model, "f(zz").is_empty());
    }

    #[test]
    fn a_field_name_which_needs_quoting_is_offered_with_its_quotes() {
        // A space would otherwise end the word, so the name has to be written
        // the way it has to be typed.
        assert_eq!(writable("count").as_deref(), Some("count"));
        assert_eq!(writable("elapsed_ms").as_deref(), Some("elapsed_ms"));
        assert_eq!(writable("two words").as_deref(), Some("'two words'"));
        assert_eq!(writable("a-b").as_deref(), Some("'a-b'"));
        // A `.` carries a word on but cannot start one.
        assert_eq!(writable("v1.2").as_deref(), Some("v1.2"));
        assert_eq!(writable(".x").as_deref(), Some("'.x'"));
        // A quote of its own is written in the other kind.
        assert_eq!(writable("it's").as_deref(), Some("\"it's\""));
        // A paren could not be read back out of what `Column` prints, so a
        // name holding one cannot be offered at all.
        assert_eq!(writable("f(x)"), None);

        // And what is offered names the field it was offered for.
        for field in ["count", "two words", "it's", "say \"hi\""] {
            let args = parse_args(&format!("field({})", writable(field).unwrap())).unwrap();
            let (text, ..) = column_text(&args[0]).unwrap();
            assert_eq!(text.parse(), Ok(Column::Field(field.to_owned())), "{field}");
        }
    }

    #[test]
    fn a_half_typed_group_is_finished_with_the_ids_of_the_groups() {
        let model = grouped_model();
        assert_eq!(
            finished(&model, "group(fo"),
            ["group(foo.1) ", "group(foo.2) "]
        );
        assert_eq!(finished(&model, "-g(l"), ["-group(load) "]);
        // Every id, in the order `fields by event` lists them in, the one
        // with no message last -- unquoted, since a dot and a digit start an
        // atom.
        assert_eq!(
            finished(&model, "gr("),
            [
                "group(foo.1) ",
                "group(foo.2) ",
                "group(load) ",
                "group(.1) "
            ]
        );
    }

    #[test]
    fn a_half_typed_word_could_be_the_start_of_a_call() {
        // `f` begins `field(` as much as it begins `filename`, so both are
        // offered, once each; the parens are not followed by a space, since
        // what comes next is the field name rather than the next argument.
        assert_eq!(column_candidates("f"), ["filename ", "field("]);
        assert_eq!(column_candidates("-fi"), ["-filename ", "-field("]);
        assert_eq!(column_candidates("field"), ["field("]);
        // No column's name starts with `g`, so a group is all it can begin.
        assert_eq!(column_candidates("g"), ["group("]);
        assert_eq!(column_candidates("+gr"), ["+group("]);
        assert_eq!(column_candidates("x"), Vec::<String>::new());
        assert_eq!(column_candidates("fields"), Vec::<String>::new());
    }

    #[test]
    fn a_placeholder_is_offered_only_for_an_argument_not_yet_typed() {
        // Counted off the placeholder itself, so that the cursor lands in
        // front of it rather than somewhere inside.
        assert_eq!(
            placeholder_arg(0, None, "<TERM?>"),
            Completion::Placeholder("<TERM?>".to_owned(), 7)
        );
        // An argument already typed is one the placeholder would replace, and
        // a second argument is one none of these commands takes.
        let args = parse_args("term").unwrap();
        assert_eq!(
            placeholder_arg(0, args.first(), "<TERM?>"),
            Completion::None
        );
        assert_eq!(placeholder_arg(1, None, "<TERM?>"), Completion::None);
    }
}
