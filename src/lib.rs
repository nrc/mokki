use std::path::PathBuf;

use crate::{
    input::{CommandInput, FileInput, Input, NoInput},
    model::Model,
};

mod cmd;
mod display;
mod input;
mod json;
mod model;
mod run;
mod session;
mod tui;

pub fn run_tui(opts: Options) -> Result<(), Vec<String>> {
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
fn unless_errors<T>(value: T, errors: Vec<String>) -> Result<T, Vec<String>> {
    if errors.is_empty() {
        Ok(value)
    } else {
        Err(errors)
    }
}

impl Options {
    fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        // Naming neither is allowed: the session opens on [`NoInput`] and waits
        // for whatever is typed at the prompt. Naming both is still a mistake,
        // since there is no order in which to read them.
        if !self.input_files.is_empty() && self.cmd_line.is_some() {
            errors.push("expected either input files or a command line, but not both".to_owned());
        }

        unless_errors((), errors)
    }

    /// Open whichever input the options describe: the listed files, the
    /// command line, or nothing at all.
    ///
    /// Opening happens here, before the TUI starts, because this is the last
    /// point at which a failure can be printed: an error reported once the TUI
    /// holds the terminal would be wiped by the alternate screen.
    ///
    /// precondition: `self.validate().is_ok()`
    fn input(&self) -> Result<Box<dyn Input>, Vec<String>> {
        if let Some(cmd_line) = &self.cmd_line {
            Ok(Box::new(CommandInput::new(cmd_line)?))
        } else if self.input_files.is_empty() {
            // Nothing named, so nothing to read or to fail on -- an empty
            // session, which a command typed at the prompt can still fill.
            Ok(Box::new(NoInput))
        } else {
            // Strict: a file which cannot be read, or a line which is not a
            // tracing event, stops us here.
            // todo carry on with `FileInput::new_lossy` and show the problems
            // in the status bar, once the status bar shows anything
            Ok(Box::new(FileInput::new(self.input_files.clone())?))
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
        fn refresh(&mut self) -> Result<(), Vec<String>> {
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
    fn a_result_is_ok_only_when_nothing_was_collected() {
        assert_eq!(unless_errors(1, Vec::new()), Ok(1));
        let bad = vec!["broken".to_owned()];
        assert_eq!(unless_errors(1, bad.clone()), Err(bad));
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
        let errors = options(&["a.log"], Some("cargo run"))
            .validate()
            .unwrap_err();
        assert_eq!(
            errors,
            ["expected either input files or a command line, but not both"]
        );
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

        let input = options(&[path.to_str().unwrap()], None).input();
        // `FileInput` reads everything up front, so the file has done its job
        // by now; removing it before asserting keeps a failure from leaving it
        // behind.
        fs::remove_file(&path).unwrap();

        assert_eq!(input.unwrap().to_string(), path.display().to_string());
    }

    #[test]
    fn unreadable_files_are_reported_rather_than_opened() {
        let missing = std::env::temp_dir().join("sawmill-no-such-file.log");
        // `Box<dyn Input>` is not `Debug`, so the error comes out by pattern
        // rather than through `unwrap_err`.
        let Err(errors) = options(&[missing.to_str().unwrap()], None).input() else {
            panic!("a file which is not there should not open");
        };

        assert_eq!(errors.len(), 1);
        assert!(
            errors[0].starts_with(&missing.display().to_string()),
            "{errors:?}"
        );
    }

    #[test]
    fn no_input_opens_on_nothing() {
        let input = options(&[], None).input().unwrap();
        assert_eq!(input.to_string(), "No input");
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
        // `true` produces no events, which is enough: the input names the
        // command line it was given.
        let input = options(&[], Some("true")).input().unwrap();
        assert_eq!(input.to_string(), "true");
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
