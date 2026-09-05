use std::path::PathBuf;

mod input;
pub mod json;
mod model;
mod run;
mod session;
mod tui;

pub fn run_tui(opts: Options) -> Result<(), Vec<String>> {
    // Nothing which can fail on startup may run once the TUI has the terminal,
    // since an error message printed there would be wiped by the alternate
    // screen (and, in raw mode, would not even start on a new line).
    opts.validate()?;

    tui::run()
}

pub struct Options {
    pub input_files: Vec<PathBuf>,
    pub cmd_line: Option<String>,
    pub session_file: Option<PathBuf>,
}

impl Options {
    fn validate(&self) -> Result<(), Vec<String>> {
        let mut errors = Vec::new();

        match (self.input_files.is_empty(), self.cmd_line.is_some()) {
            (true, false) => {
                errors.push("expected either input files or a command line".to_owned())
            }
            (false, true) => errors
                .push("expected either input files or a command line, but not both".to_owned()),
            _ => {}
        }

        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn neither_input_is_an_error() {
        let errors = options(&[], None).validate().unwrap_err();
        assert_eq!(errors, ["expected either input files or a command line"]);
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
    fn run_tui_reports_invalid_options() {
        // Only the failing case can be run here: on valid options `run_tui`
        // takes over the terminal and waits for the user.
        assert!(run_tui(options(&[], None)).is_err());
        assert!(options(&["a.log"], None).validate().is_ok());
    }
}
