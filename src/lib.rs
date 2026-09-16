use std::path::PathBuf;

use crate::{
    data::model::Model,
    input::{Input, InputSource},
};

mod cmd;
mod data;
mod errors;
mod input;
mod session;
mod tui;

pub use errors::Error;
// Both are used throughout the crate but neither is part of its interface:
// `InputError` is what a `UserError` carries, and the helper is how the paths
// which gather problems finish.
pub(crate) use errors::{InputError, UserError, unless_errors};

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
    use std::fmt;

    use super::*;
    use crate::data::json;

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
    fn the_options_name_which_input_to_open() {
        // Which source the options describe is all this decides -- opening it
        // is the source's own business, and tested there.
        assert!(matches!(
            options(&["a.log", "b.log"], None).input(),
            InputSource::Files(paths) if paths == files(&["a.log", "b.log"])
        ));
        assert!(matches!(
            options(&[], Some("cargo run")).input(),
            InputSource::CommandLine(line) if line == "cargo run"
        ));
        // Neither named is a source of its own rather than a missing one.
        assert!(matches!(options(&[], None).input(), InputSource::None));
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
