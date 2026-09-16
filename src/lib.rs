use std::{fmt, path::PathBuf};

use crate::{
    cmd::args::ParsedArg,
    input::{CommandInput, FileInput, Input, NoInput},
    model::Model,
};

mod cmd;
mod display;
mod input;
mod json;
mod model;
mod session;
mod tui;

#[derive(Debug, errare::Error)]
pub enum Error {
    #[display("expected either input files or a command line, but not both")]
    InconsistentOptions,
    #[display("unknown option: `{0}`")]
    UnknownOption(String),
    #[display("{0}")]
    #[from]
    Io(std::io::Error),
    #[display("{1}: {0}")]
    #[from]
    FileOpen(std::io::Error, String),
    #[display("multiple errors")]
    #[from]
    Multiple(Vec<Error>),
    #[display("{0}:{1}: {2}")]
    Json(String, usize, String),
}

#[derive(Debug, PartialEq, errare::Error)]
pub enum UserError {
    #[display("{0}")]
    #[from]
    InputError(InputError),
    #[display("{0}")]
    Other(String),
    #[display("{0}")]
    UnclosedParen(InputError, ParsedArg),
}

impl UserError {
    /// What the error says, with the span it points at left off.
    ///
    /// The span is where the message goes on the screen rather than part of
    /// what it says, so anything which reads the message back -- a test,
    /// another error quoting this one -- wants this and not `to_string`.
    fn message(&self) -> &str {
        match self {
            UserError::InputError(e) | UserError::UnclosedParen(e, _) => &e.message,
            UserError::Other(message) => message,
        }
    }

    /// Move the span the error points at along by `offset`.
    ///
    /// An error found while reading part of a line counts from the start of
    /// that part, and the caret is drawn against the whole line, so whoever
    /// cut the part out puts back what it removed -- as [`shift_positions`]
    /// does for the arguments which parsed.
    ///
    /// [`shift_positions`]: crate::cmd::args::shift_positions
    fn shift(self, offset: usize) -> UserError {
        match self {
            UserError::InputError(e) => UserError::InputError(e.shift(offset)),
            // The arguments which did parse are counted from the same place
            // the span is, so they move with it.
            UserError::UnclosedParen(e, arg) => UserError::UnclosedParen(
                e.shift(offset),
                cmd::args::shift_positions(vec![arg], offset)
                    .pop()
                    .expect("one argument in, one argument out"),
            ),
            // Nothing in the line to point at, so nothing to move.
            e @ UserError::Other(_) => e,
        }
    }

    /// Say what could have been typed instead, as [`InputError::suggesting`]
    /// does.
    fn suggesting(self, label: &str, suggestions: Vec<String>) -> UserError {
        match self {
            UserError::InputError(e) => UserError::InputError(e.suggesting(label, suggestions)),
            UserError::UnclosedParen(e, arg) => {
                UserError::UnclosedParen(e.suggesting(label, suggestions), arg)
            }
            UserError::Other(_) => unreachable!(),
        }
    }
}

/// Something wrong with one place in the line the user typed: what is wrong,
/// and the span to point at it with.
///
/// Positions and lengths are counted in characters rather than bytes, so that
/// they line up with the columns the line is drawn in.
#[derive(Debug, PartialEq)]
struct InputError {
    message: String,
    position: usize,
    len: usize,
    /// Some if there are (0 or more) suggestions for this error.
    ///
    /// The fields are a label for the suggestions and a list of suggestions.
    suggestions: Option<(String, Vec<String>)>,
}

impl InputError {
    /// An error about the `len` characters at `position`.
    fn new(position: usize, len: usize, message: String) -> InputError {
        InputError {
            message,
            position,
            len,
            suggestions: None,
        }
    }

    /// The same, with what could have been typed there instead. `label` says
    /// how to read the list -- "expected one of", "could be any of" -- since
    /// it is not always a list of what would have been accepted.
    fn with_suggestions(
        position: usize,
        len: usize,
        message: String,
        label: &str,
        suggestions: Vec<String>,
    ) -> InputError {
        InputError::new(position, len, message).suggesting(label, suggestions)
    }

    /// Add suggestions to an error built without them, for the caller which
    /// has the span from somewhere else -- the argument the error is about.
    fn suggesting(mut self, label: &str, suggestions: Vec<String>) -> InputError {
        self.suggestions = Some((label.to_owned(), suggestions));
        self
    }

    /// The suggestions written as one line, or `None` when there are none.
    ///
    /// A label with an empty list is still worth showing -- it says the list
    /// is empty, which is an answer -- so it is shown on its own.
    fn suggestion_line(&self) -> Option<String> {
        let (label, suggestions) = self.suggestions.as_ref()?;
        // The bullet either way: it is what sets the line apart from the
        // message above it, and a label with nothing under it is as much a
        // line of its own as a full list is.
        if suggestions.is_empty() {
            Some(format!("- {label}"))
        } else {
            Some(format!("- {label}: {}", suggestions.join(", ")))
        }
    }

    /// What is wrong at the span, without the span itself; see
    /// [`UserError::message`].
    fn message(&self) -> &str {
        &self.message
    }

    /// Where the caret goes, as `(position, length)`.
    fn span(&self) -> (usize, usize) {
        (self.position, self.len)
    }

    /// Move the span along by `offset`; see [`UserError::shift`].
    fn shift(mut self, offset: usize) -> InputError {
        self.position += offset;
        self
    }
}

/// Only the span and the message: the suggestions are a line of their own
/// wherever there is room to draw one, and this is the one-line form.
impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{},{}: {}", self.position, self.len, self.message)
    }
}

pub fn run_tui(opts: Options) -> Result<(), Error> {
    // Nothing which can fail on startup may run once the TUI has the terminal,
    // since an error message printed there would be wiped by the alternate
    // screen (and, in raw mode, would not even start on a new line).
    opts.validate()?;

    let runtime = session::Runtime::init(opts)?;
    runtime.run()
}

pub struct Options {
    pub input_files: Vec<PathBuf>,
    pub cmd_line: Option<String>,
    pub session_file: Option<PathBuf>,
}

/// `Ok(value)`, unless problems were collected on the way to it.
///
/// Every path which can fail here gathers all of its problems rather than
/// stopping at the first, so every one of them ends this way.
fn unless_errors<T>(value: T, errors: Vec<Error>) -> Result<T, Error> {
    if errors.is_empty() {
        Ok(value)
    } else {
        Err(errors.into())
    }
}

impl Options {
    fn validate(&self) -> Result<(), Error> {
        // Naming neither is allowed: the session opens on [`NoInput`] and waits
        // for whatever is typed at the prompt. Naming both is still a mistake,
        // since there is no order in which to read them.
        if !self.input_files.is_empty() && self.cmd_line.is_some() {
            return Err(Error::InconsistentOptions);
        }

        Ok(())
    }

    /// Extract whichever input the options describe: the listed files, the
    /// command line, or nothing at all.
    ///
    /// precondition: `self.validate().is_ok()`
    fn input(&self) -> InputSource {
        if let Some(cmd_line) = &self.cmd_line {
            InputSource::CommandLine(cmd_line.clone())
        } else if self.input_files.is_empty() {
            InputSource::None
        } else {
            InputSource::Files(self.input_files.clone())
        }
    }
}

#[derive(Clone, Debug)]
enum InputSource {
    None,
    Files(Vec<PathBuf>),
    CommandLine(String),
}

impl InputSource {
    /// Opening happens here, before the TUI starts, because this is the last
    /// point at which a failure can be printed: an error reported once the TUI
    /// holds the terminal would be wiped by the alternate screen.
    ///
    fn open(self) -> Result<Box<dyn Input>, Error> {
        match self {
            InputSource::None => Ok(Box::new(NoInput)),
            // todo carry on with `FileInput::new_lossy` and show the problems
            // in the status bar, once the status bar shows anything
            InputSource::Files(paths) => Ok(Box::new(FileInput::new(paths)?)),
            InputSource::CommandLine(l) => Ok(Box::new(CommandInput::new(l)?)),
        }
    }
}

impl fmt::Display for InputSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputSource::None => write!(f, "No input"),
            InputSource::Files(paths) => {
                for (i, path) in paths.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                Ok(())
            }
            InputSource::CommandLine(cmd_line) => f.write_str(cmd_line),
        }
    }
}

/// Read everything the input has for us into a fresh [`Model`].
///
/// Neither input blocks: files have been read whole by the time they get here,
/// while a command which has only just started often has nothing to give yet.
/// Either way this is only the model as it stands at startup -- events which
/// arrive later come in through [`Input::refresh`].
fn parse_input(input: &mut dyn Input) -> Model {
    let mut model = Model::new();
    for event in input.events() {
        model.push(&event);
    }

    model
}

#[cfg(test)]
mod tests {
    use std::{fmt, fs};

    use super::*;

    /// An input over a fixed list of events, so that the tests here do not have
    /// to go through a file or a command to get one.
    struct Fake(Vec<json::Event>);

    impl fmt::Display for Fake {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fake")
        }
    }

    impl Input for Fake {
        fn refresh(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn next_event(&mut self) -> Option<json::Event> {
            if self.0.is_empty() {
                None
            } else {
                Some(self.0.remove(0))
            }
        }
    }

    fn fake(lines: &[&str]) -> Fake {
        Fake(
            lines
                .iter()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect(),
        )
    }

    /// One line of tracing's JSON, so that a file has something to read.
    const LINE: &str = concat!(r#"{"level":"INFO","fields":{"message":"one"}}"#, "\n");

    fn files(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    fn options(input_files: &[&str], cmd_line: Option<&str>) -> Options {
        Options {
            input_files: files(input_files),
            cmd_line: cmd_line.map(str::to_owned),
            session_file: None,
        }
    }

    #[test]
    fn an_error_with_no_suggestions_has_no_line_of_them() {
        // The line is only drawn when there is one, so an error built without
        // suggestions must not turn into one with an empty list.
        let error = InputError::new(2, 3, "no good".to_owned());
        assert_eq!(error.suggestion_line(), None);
        assert_eq!(error.span(), (2, 3));
        assert_eq!(error.to_string(), "2,3: no good");
    }

    #[test]
    fn suggestions_are_listed_after_their_label() {
        let error = InputError::with_suggestions(
            0,
            1,
            "no good".to_owned(),
            "expected one of",
            vec!["a".to_owned(), "b".to_owned()],
        );
        assert_eq!(
            error.suggestion_line(),
            Some("- expected one of: a, b".to_owned())
        );
        // The list is a line of its own, so it stays out of what the error
        // says and out of the way of a test which reads that back.
        assert_eq!(error.message(), "no good");
        assert_eq!(error.to_string(), "0,1: no good");
    }

    #[test]
    fn a_label_with_nothing_under_it_is_still_shown() {
        // An empty list is an answer -- there is nothing to suggest -- and
        // "expected one of: " with nothing after it would read as a bug.
        let error = InputError::with_suggestions(0, 1, "no good".to_owned(), "none left", vec![]);
        assert_eq!(error.suggestion_line(), Some("- none left".to_owned()));
    }

    #[test]
    fn shifting_an_error_moves_the_span_and_leaves_the_rest() {
        let error = UserError::from(InputError::with_suggestions(
            1,
            2,
            "no good".to_owned(),
            "try",
            vec!["a".to_owned()],
        ))
        .shift(4);
        let UserError::InputError(error) = error else {
            panic!("an input error stays one");
        };
        assert_eq!(error.span(), (5, 2));
        assert_eq!(error.suggestion_line(), Some("- try: a".to_owned()));
    }

    #[test]
    fn a_result_is_ok_only_when_nothing_was_collected() {
        unless_errors(1, Vec::new()).unwrap();

        let bad = vec![Error::InconsistentOptions];
        unless_errors(1, bad).unwrap_err();
    }

    #[test]
    fn input_files_alone_are_valid() {
        assert!(options(&["a.log", "b.log"], None).validate().is_ok());
    }

    #[test]
    fn a_command_line_alone_is_valid() {
        assert!(options(&[], Some("cargo run")).validate().is_ok());
    }

    #[test]
    fn neither_input_is_valid() {
        // Starting with nothing to read is a way to use the tool, not a
        // mistake: the session opens empty and waits to be told what to read.
        assert!(options(&[], None).validate().is_ok());
    }

    #[test]
    fn both_inputs_are_an_error() {
        options(&["a.log"], Some("cargo run"))
            .validate()
            .unwrap_err();
    }

    #[test]
    fn a_session_file_is_optional_either_way() {
        let mut opts = options(&["a.log"], None);
        assert!(opts.validate().is_ok());
        opts.session_file = Some(PathBuf::from("session.json"));
        assert!(opts.validate().is_ok());
    }

    #[test]
    fn input_files_are_opened() {
        let path = std::env::temp_dir().join(format!("sawmill-options-{}.log", std::process::id()));
        fs::write(&path, LINE).unwrap();

        let source = options(&[path.to_str().unwrap()], None).input();
        // Naming the input is the source's job rather than the opened input's:
        // the session keeps the source, so that what it was started on can be
        // named again -- and opened again -- after the state is restored.
        assert_eq!(source.to_string(), path.display().to_string());

        let input = source.open();
        // `FileInput` reads everything up front, so the file has done its job
        // by now; removing it before asserting keeps a failure from leaving it
        // behind.
        fs::remove_file(&path).unwrap();

        assert!(input.is_ok(), "a file which is there should open");
    }

    #[test]
    fn several_input_files_are_named_as_one_input() {
        // The name is what the status bar says the session was started on, so
        // it has to hold every file rather than just the first of them.
        let source = options(&["a.log", "b.log"], None).input();
        assert_eq!(source.to_string(), "a.log, b.log");
    }

    #[test]
    fn unreadable_files_are_reported_rather_than_opened() {
        let missing = std::env::temp_dir().join("sawmill-no-such-file.log");
        // `Box<dyn Input>` is not `Debug`, so the error comes out by pattern
        // rather than through `unwrap_err`.
        let Err(error) = options(&[missing.to_str().unwrap()], None).input().open() else {
            panic!("a file which is not there should not open");
        };

        // Opening gathers every problem before it reports any, so one missing
        // file still arrives as a `Multiple` -- of one.
        let Error::Multiple(errors) = &error else {
            panic!("a failure to open is reported with the others: {error:?}");
        };
        assert_eq!(errors.len(), 1, "{errors:?}");
        let message = errors[0].to_string();
        assert!(
            message.contains(&missing.display().to_string()),
            "{message}"
        );
    }

    #[test]
    fn no_input_opens_on_nothing() {
        // Nothing named still has a name, since the status bar shows it.
        let source = options(&[], None).input();
        assert_eq!(source.to_string(), "No input");
        assert!(source.open().is_ok(), "nothing to read is not a failure");
    }

    #[test]
    fn a_runtime_is_built_from_options_with_no_input() {
        // The whole startup path, stopping just short of taking the terminal:
        // nothing to read is not an error anywhere along it.
        let opts = options(&[], None);
        opts.validate().unwrap();
        assert!(session::Runtime::init(opts).is_ok());
    }

    #[test]
    fn a_command_line_is_run() {
        // `true` produces no events, which is enough: the source names the
        // command line it was given, and opening it runs that line.
        let source = options(&[], Some("true")).input();
        assert_eq!(source.to_string(), "true");
        assert!(source.open().is_ok(), "`true` should run");
    }

    #[test]
    fn every_event_in_the_input_reaches_the_model() {
        let mut input = fake(&[
            r#"{"level":"INFO","fields":{"message":"one"}}"#,
            r#"{"level":"WARN","fields":{"message":"two"}}"#,
        ]);
        let model = parse_input(&mut input);

        assert_eq!(model.event_count(), 2);
        // Drained, not copied: the events are the model's now, and refreshing
        // the input must not hand the same ones over again.
        assert!(input.next_event().is_none());
    }

    #[test]
    fn an_input_with_nothing_yet_gives_an_empty_model() {
        // The ordinary case for a command, which has barely started running by
        // the time we read it.
        let model = parse_input(&mut fake(&[]));
        assert_eq!(model.event_count(), 0);
    }

    #[test]
    fn run_tui_reports_invalid_options() {
        // Only the failing case can be run here: on valid options `run_tui`
        // takes over the terminal and waits for the user.
        assert!(run_tui(options(&["a.log"], Some("cargo run"))).is_err());
    }
}
