use std::path::PathBuf;

mod json;
mod run;
mod session;
mod tui;

pub struct Options {
    pub input_files: Vec<PathBuf>,
    pub cmd_line: Option<String>,
    pub session_file: Option<PathBuf>,
}

impl Options {
    fn validate(&self) -> Result<(), Vec<String>> {
        Ok(())
    }
}
