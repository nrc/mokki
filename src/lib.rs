use std::path::PathBuf;

mod input;
pub mod json;
mod model;
mod run;
mod session;
mod tui;

pub fn run_tui(opts: Options) -> Result<(), Vec<String>> {
    opts.validate()?;

    Ok(())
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
