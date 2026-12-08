use std::{path::PathBuf, sync::Arc};

use crate::{input::InputSource, session::View, tui::Tui};

mod cmd;
mod data;
mod errors;
mod input;
mod session;
mod tui;

pub use errors::Error;
use errors::{InputError, UserError, unless_errors};

const DEFAULT_SESSION_FILE: &str = "sawmill-session.json";

pub fn run_tui(opts: Options) -> Result<(), Error> {
    // Nothing which can fail on startup may run once the TUI has the terminal,
    // since an error message printed there would be wiped by the alternate
    // screen (and, in raw mode, would not even start on a new line).
    opts.validate()?;

    let watch = opts.watch;
    let (session, input) = session::Session::init(opts)?;
    let mut view = Tui::new(Arc::clone(&session));
    session::wake_on_output(&session.lock().expect("session lock poisoned"), &view);
    if watch {
        session::start_reloader(&session, &view, input);
    }

    view.run()
}

pub struct Options {
    pub input_files: Vec<PathBuf>,
    pub cmd_line: Option<String>,
    /// Where to run `cmd_line`, if not in the current directory.
    pub working_dir: Option<PathBuf>,
    pub session_file: Option<PathBuf>,
    pub persist: bool,
    pub watch: bool,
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
            InputSource::CommandLine(cmd_line.clone(), self.working_dir.clone())
        } else if self.input_files.is_empty() {
            InputSource::None
        } else {
            InputSource::Files(self.input_files.clone())
        }
    }

    /// The session file named with `-s`, or the default one when none was.
    fn session_file(&self) -> PathBuf {
        self.session_file
            .clone()
            .unwrap_or_else(|| DEFAULT_SESSION_FILE.into())
    }

    /// The returned bool indicates if the user supplied the session file.
    fn in_session_file(&self) -> (PathBuf, bool) {
        (self.session_file(), self.session_file.is_some())
    }

    fn out_session_file(&self) -> Option<PathBuf> {
        self.persist.then(|| self.session_file())
    }
}

/// A directory of its own for a test which writes files, removed when it goes
/// out of scope.
#[cfg(test)]
pub(crate) struct TempDir(pub(crate) PathBuf);

#[cfg(test)]
impl TempDir {
    pub(crate) fn new() -> TempDir {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Numbered as well as named after the process: the tests of one run
        // go on at the same time, and each wants a directory to itself.
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sawmill-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    /// Where a file of this name would go in the directory, without making it.
    pub(crate) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// A file in the directory holding `contents`.
    pub(crate) fn write(&self, name: &str, contents: &str) -> PathBuf {
        let path = self.path(name);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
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
            working_dir: None,
            session_file: None,
            persist: false,
            watch: false,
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
    fn the_options_name_which_input_to_open() {
        // Which source the options describe is all this decides -- opening it
        // is the source's own business, and tested there.
        assert!(matches!(
            options(&["a.log", "b.log"], None).input(),
            InputSource::Files(paths) if paths == files(&["a.log", "b.log"])
        ));
        assert!(matches!(
            options(&[], Some("cargo run")).input(),
            InputSource::CommandLine(line, None) if line == "cargo run"
        ));
        // Neither named is a source of its own rather than a missing one.
        assert!(matches!(options(&[], None).input(), InputSource::None));
    }

    #[test]
    fn a_session_is_started_from_options_with_no_input() {
        // The whole startup path, stopping just short of taking the terminal:
        // nothing to read is not an error anywhere along it.
        let opts = options(&[], None);
        opts.validate().unwrap();
        assert!(session::Session::init(opts).is_ok());
    }

    #[test]
    fn run_tui_reports_invalid_options() {
        // Only the failing case can be run here: on valid options `run_tui`
        // takes over the terminal and waits for the user.
        assert!(run_tui(options(&["a.log"], Some("cargo run"))).is_err());
    }
}
