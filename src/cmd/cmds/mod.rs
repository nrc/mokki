use std::path::{Path, PathBuf};

use crate::{
    UserError,
    cmd::{
        Column, Command, FIELD_CALL,
        args::{Atom, ParsedArg, ParsedArgKind},
        column_text, lookup_cmd, quote,
    },
    data::model::Model,
    input::InputSource,
    session::{
        Completion, Key, KeyPress, Scroll, Session, SidebarController, SidebarOverflow, View,
    },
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
  - `thread` - either `thread_name` or `thread_id`.
  - `field(NAME)` - a custom field called NAME.
"
    };
}

mod clear;
mod close;
mod column_tree;
mod columns;
mod dirs;
mod exit;
mod fields;
mod filter;
mod help;
mod highlight;
mod history;
mod open;
mod refresh;
mod reset;
mod run;
mod search;
mod show;
mod sort;
mod spans;
mod stdout;
mod targets;

#[rustfmt::skip]
pub const COMMANDS: [Command; 20] = [
    Command::help(),
    Command::exit(),

    Command::filter(),
    Command::search(),
    Command::sort(),
    Command::columns(),
    Command::fields(),
    Command::highlight(),

    Command::spans(),
    Command::targets(),
    Command::dirs(),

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
pub const CMD_HELP_BREAKS: [bool; 20] = [
    false, true,
    false, false, false, false, false, true,
    false, false, true,
    false, false, false, true,
    false, false, false, false, false,
];

/// A side bar which is a page of text to read: the help, and the list of
/// fields.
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
}

impl TextSidebar {
    pub(super) fn new(command: &'static str, title: String, text: String) -> TextSidebar {
        TextSidebar {
            command,
            title,
            text,
            indent: SidebarOverflow::INDENT,
        }
    }

    /// Indent a wrapped line's continuations by `indent` columns rather than
    /// the usual amount.
    pub(super) fn with_indent(self, indent: usize) -> TextSidebar {
        TextSidebar { indent, ..self }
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

    fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
        scroll_page(key, view);
    }
}

/// Move a side bar which is a page to read by the key pressed on it, for
/// [`TextSidebar`] and the side bar `show` opens.
fn scroll_page(key: KeyPress, view: &dyn View) {
    let by = match key.key {
        Key::Up => Scroll::Up,
        Key::Down => Scroll::Down,
        Key::PageUp => Scroll::PageUp,
        Key::PageDown => Scroll::PageDown,
        // Everything else is nothing to do with reading a page: the keys
        // which run commands are the command input's, and the user is one
        // esc away from them.
        _ => return,
    };
    view.scroll_sidebar(by);
}

/// The word `show` and `reset` read as every command there is, as `close`
/// reads it as every file.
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

/// The names an argument which names a command could be finished as, for
/// `help`, `show` and `reset`, with `extra` -- the other words the argument
/// can be -- offered after them.
fn complete_command_name(index: usize, arg: Option<&ParsedArg>, extra: &[&str]) -> Completion {
    if index > 0 {
        return Completion::None;
    }

    let arg = match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => a.text.as_str(),
        None => "",
        _ => return Completion::None,
    };

    // A finished name is followed by a space: the word is done, and whatever
    // the user types next is the next thing rather than more of it.
    //
    // The words come from the commands themselves, so a word which starts both
    // a name and one of that command's aliases is offered once, as the name --
    // the argument names a command, and both spellings reach the same one.
    COMMANDS
        .iter()
        .flat_map(|c| c.completion_names(arg))
        .chain(extra.iter().copied().filter(|w| w.starts_with(arg)))
        .map(|c| format!("{c} "))
        .collect::<Vec<_>>()
        .into()
}

/// A session with nothing read into it and nothing shown, for a command's
/// tests to run it in.
#[cfg(test)]
fn session() -> Session {
    Session::new(InputSource::None, Model::new(), None)
}

/// Run `command` in `session` with the arguments a typed line would have
/// carried it.
#[cfg(test)]
fn exec(session: &mut Session, command: &Command, args: &str) -> Result<(), UserError> {
    let args = crate::cmd::args::parse_args(args).expect("the arguments parse");
    (command.exec)(session, args)
}

/// Run `command` in a fresh [`session`]: the session it leaves behind.
#[cfg(test)]
fn exec_args(command: &Command, args: &str) -> Result<Session, UserError> {
    let mut session = session();
    exec(&mut session, command, args)?;
    Ok(session)
}

/// Run a command which is not written yet, and check that it really does
/// nothing: a name which is taken but blows up when it is typed would be worse
/// than no name at all.
///
/// Here rather than in each of their files, since every one of them is checked
/// the same way -- and it goes when the last of them is written.
#[cfg(test)]
fn assert_does_nothing(command: &Command) {
    use crate::session::State;

    let name = command.name;
    let mut session = session();
    exec(&mut session, command, "").unwrap();
    let (state, view) = (session.state, session.view_state);

    // `State` is not `PartialEq` -- a whole session's worth of state is not a
    // value -- so what is checked is each part of it.
    let default = State::default();
    assert_eq!(state.columns, default.columns, "{name}");
    assert_eq!(state.sort, default.sort, "{name}");
    assert_eq!(state.filter, default.filter, "{name}");
    assert_eq!(state.sort_filters, default.sort_filters, "{name}");
    assert_eq!(state.search, default.search, "{name}");
    assert!(view.side_bar.is_none(), "{name}");
    assert!(!view.terminate, "{name}");
}

fn no_args_complete(
    _model: &Model,
    _input: &InputSource,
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
/// `candidates` is what that word could be finished as, which is where the two
/// commands differ: `sort` reads a `+` or `-` in front of a name and `columns`
/// does not.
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
        Some(ParsedArgKind::Atom(a)) if !a.quoted => {
            let mut names = candidates(&a.text);
            names.extend(field_call_candidate(&a.text));
            names
        }
        Some(ParsedArgKind::Call(name, args)) => complete_field_call(model, name, args),
        // A quoted name is text rather than a column, as a quoted name in the
        // finished part of the group is.
        Some(_) => return Completion::None,
        None => {
            let mut names = candidates("");
            names.extend(field_call_candidate(""));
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
            text.parse::<Column>().ok()?;
            Some(text)
        }
        _ => None,
    }
}

/// `field(` as a way of finishing a half-typed word, for the commands which
/// take a column name.
///
/// Not followed by a space: the parens are the start of the argument rather
/// than the whole of it, so what comes next is the field name.
fn field_call_candidate(typed: &str) -> Option<String> {
    FIELD_CALL
        .starts_with(typed)
        .then(|| format!("{FIELD_CALL}("))
}

/// The field columns a half-typed call could be finished as: `f(co` could be
/// `field(count)`.
///
/// The word in front of the parens is written out in full, since a prefix of
/// it is a way of typing the call rather than another spelling of it, and a
/// sign in front of that is carried along as it is on a word.
fn complete_field_call(model: &Model, name: &Atom, args: &[ParsedArg]) -> Vec<String> {
    if name.quoted {
        return Vec::new();
    }
    let (sign, word) = match name.text.starts_with(['+', '-']) {
        true => name.text.split_at(1),
        false => ("", name.text.as_str()),
    };
    if word.is_empty() || !FIELD_CALL.starts_with(word) {
        return Vec::new();
    }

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

    model
        .field_names()
        .iter()
        .filter(|field| field.starts_with(typed))
        .filter_map(|field| Some(format!("{sign}{FIELD_CALL}({}) ", writable(field)?)))
        .collect()
}

/// A field name as it has to be typed to name a column: quoted when it holds
/// anything which would otherwise end the word, and `None` for the names which
/// cannot be written at all.
///
/// A quote of its own would have to be escaped, and there is nothing to escape
/// it with; a paren could not be read back out of what `Column` prints.
fn writable(field: &str) -> Option<String> {
    if field.contains(['\'', '(', ')']) {
        return None;
    }
    match field
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        true => Some(field.to_owned()),
        false => Some(format!("'{field}'")),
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

/// The files a message names, as the status bar lists the input.
fn file_list(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// A path as it has to be typed to be one argument: bare when it is a plain
/// word, which reads back as itself, and quoted when it holds anything else.
fn typed_path(path: &Path) -> String {
    let text = path.display().to_string();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    // `.` carries a word on but does not start one.
    let bare = text.starts_with(word) && text.chars().all(|c| word(c) || c == '.');
    // `all` is a word `close` reads as every file, so a file of that name has
    // to be quoted to be told apart from it.
    if bare && text != close::ALL {
        text
    } else {
        quote(&text, '\'')
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cmd::args::parse_args, data::json};

    /// A model over one event carrying three fields, two of which share a
    /// first letter.
    fn model() -> Model {
        [r#"{"level":"INFO","fields":{"message":"a","count":3,"cached":true}}"#]
            .iter()
            .map(|line| serde_json::from_str::<json::Event>(line).unwrap())
            .collect()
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
        // A quote of its own would have to be escaped and there is nothing to
        // escape it with; a paren could not be read back out of what `Column`
        // prints. Neither can be offered at all.
        assert_eq!(writable("it's"), None);
        assert_eq!(writable("f(x)"), None);
    }

    #[test]
    fn a_half_typed_word_could_be_the_start_of_a_call() {
        // `f` begins `field(` as much as it begins `filename`, so both are
        // offered; the parens are not followed by a space, since what comes
        // next is the field name rather than the next argument.
        assert_eq!(field_call_candidate("f").as_deref(), Some("field("));
        assert_eq!(field_call_candidate("").as_deref(), Some("field("));
        assert_eq!(field_call_candidate("field").as_deref(), Some("field("));
        assert_eq!(field_call_candidate("g"), None);
        assert_eq!(field_call_candidate("fields"), None);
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
