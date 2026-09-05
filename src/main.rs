use std::path::PathBuf;

use clap::Parser;
use sawmill::{Options, run_tui};

/// A tool for displaying, processing, and querying logs and traces.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Interpret the trailing text as a list of input filenames rather than a command line.
    #[arg(short = 'f')]
    files: bool,

    /// Session file to use.
    #[arg(short = 's', value_name = "filename")]
    session_file: Option<PathBuf>,

    /// Input filenames if -f is given, otherwise a command line string.
    #[arg(value_name = "text")]
    text: Vec<String>,
}

impl From<Args> for Options {
    fn from(args: Args) -> Options {
        let Args {
            files,
            session_file,
            text,
        } = args;

        let (input_files, cmd_line) = if files {
            (text.into_iter().map(PathBuf::from).collect(), None)
        } else if text.is_empty() {
            (Vec::new(), None)
        } else {
            (Vec::new(), Some(text.join(" ")))
        };

        Options {
            input_files,
            cmd_line,
            session_file,
        }
    }
}

fn main() {
    let options = Options::from(Args::parse());

    if let Err(errors) = run_tui(options) {
        for e in &errors {
            eprintln!("error: {e}");
        }
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse a command line as the binary would, argv[0] included.
    fn options(args: &[&str]) -> Options {
        let mut argv = vec!["sawmill"];
        argv.extend_from_slice(args);
        Options::from(Args::parse_from(argv))
    }

    #[test]
    fn trailing_text_is_a_command_line() {
        let opts = options(&["cargo", "run"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("cargo run"));
        assert!(opts.input_files.is_empty());
    }

    #[test]
    fn dash_f_makes_the_text_filenames() {
        let opts = options(&["-f", "a.log", "b.log"]);
        assert_eq!(
            opts.input_files,
            [PathBuf::from("a.log"), PathBuf::from("b.log")]
        );
        assert_eq!(opts.cmd_line, None);
    }

    #[test]
    fn no_text_gives_neither_input() {
        // `run_tui` rejects this; the conversion itself must not invent an
        // empty command line for it to reject as a command line instead.
        let opts = options(&[]);
        assert!(opts.input_files.is_empty());
        assert_eq!(opts.cmd_line, None);
    }

    #[test]
    fn dash_f_without_filenames_gives_neither_input() {
        let opts = options(&["-f"]);
        assert!(opts.input_files.is_empty());
        assert_eq!(opts.cmd_line, None);
    }

    #[test]
    fn the_session_file_is_kept_with_either_input() {
        let opts = options(&["-s", "session.json", "cargo", "run"]);
        assert_eq!(opts.session_file, Some(PathBuf::from("session.json")));
        assert_eq!(opts.cmd_line.as_deref(), Some("cargo run"));

        let opts = options(&["-f", "-s", "session.json", "a.log"]);
        assert_eq!(opts.session_file, Some(PathBuf::from("session.json")));
        assert_eq!(opts.input_files, [PathBuf::from("a.log")]);
    }

    #[test]
    fn the_session_file_is_optional() {
        assert_eq!(options(&["cargo", "run"]).session_file, None);
    }

    #[test]
    fn the_command_line_is_rejoined_with_spaces() {
        // The shell has already split and unquoted the arguments, so a quoted
        // argument comes back as plain words: `sawmill 'echo  a b'` and
        // `sawmill echo a b` are the same command line by the time we see it.
        let opts = options(&["echo", "a b"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("echo a b"));
    }

    #[test]
    fn a_command_line_may_start_with_a_dash() {
        // Only after `--`, since clap would otherwise read it as a flag.
        let opts = options(&["--", "--version"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("--version"));
    }

    #[test]
    fn args_are_a_valid_clap_command() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}
