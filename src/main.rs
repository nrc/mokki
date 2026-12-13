use std::path::PathBuf;

use clap::Parser;
use mokki::{Options, run_tui};

/// A tool for displaying, processing, and querying logs and traces.
#[derive(Parser)]
#[command(version)]
struct Args {
    /// Treat the trailing text as a list of input filenames, not a command line.
    #[arg(short = 'f')]
    files: bool,

    /// Session file to use.
    #[arg(short = 's', value_name = "filename")]
    session_file: Option<PathBuf>,

    /// Directory to run the command line in.
    #[arg(
        short = 'C',
        long = "dir",
        value_name = "dir",
        conflicts_with = "files"
    )]
    dir: Option<PathBuf>,

    /// Do not persist the session to a session file.
    #[arg(long)]
    no_persist: bool,

    /// Do not watch files for changes.
    #[arg(long)]
    no_watch: bool,

    /// Input filenames if -f is given, otherwise a command line string.
    #[arg(value_name = "text")]
    text: Vec<String>,
}

impl From<Args> for Options {
    fn from(args: Args) -> Options {
        let Args {
            files,
            session_file,
            dir,
            no_persist,
            no_watch,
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
            working_dir: dir,
            session_file,
            persist: !no_persist,
            watch: !no_watch,
        }
    }
}

fn main() {
    let options = Options::from(Args::parse());

    if let Err(e) = run_tui(options) {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Parse a command line as the binary would, argv[0] included.
    fn options(args: &[&str]) -> Options {
        let mut argv = vec!["mokki"];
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
        // `run_tui` opens on nothing at all; the conversion must not invent an
        // empty command line for it to run instead.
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
    fn the_directory_is_kept_with_the_command_line() {
        let opts = options(&["-C", "../app", "cargo", "run"]);
        assert_eq!(opts.working_dir, Some(PathBuf::from("../app")));
        assert_eq!(opts.cmd_line.as_deref(), Some("cargo run"));
        assert_eq!(options(&["cargo", "run"]).working_dir, None);
    }

    #[test]
    fn a_directory_for_files_is_an_error() {
        // They are read from where they are named, so it would do nothing.
        assert!(Args::try_parse_from(["mokki", "-C", "../app", "-f", "a.log"]).is_err());
    }

    #[test]
    fn the_command_line_is_rejoined_with_spaces() {
        // The shell has already split and unquoted the arguments, so a quoted
        // argument comes back as plain words: `mokki 'echo  a b'` and
        // `mokki echo a b` are the same command line by the time we see it.
        let opts = options(&["echo", "a b"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("echo a b"));
    }

    #[test]
    fn a_command_line_may_start_with_a_dash() {
        // Only after `--`, since clap would otherwise read it as a flag.
        let opts = options(&["--", "--version"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("--version"));
    }

    /// Both are things the session does unless told not to, so the flag turns
    /// the field off rather than on -- a command line without either asks for
    /// both.
    #[test]
    fn persisting_and_watching_are_on_by_default() {
        let opts = options(&["cargo", "run"]);
        assert!(opts.persist);
        assert!(opts.watch);
    }

    #[test]
    fn no_persist_and_no_watch_turn_them_off() {
        let opts = options(&["--no-persist", "cargo", "run"]);
        assert!(!opts.persist);
        assert!(opts.watch);

        let opts = options(&["--no-watch", "cargo", "run"]);
        assert!(opts.persist);
        assert!(!opts.watch);

        let opts = options(&["--no-persist", "--no-watch", "-f", "a.log"]);
        assert!(!opts.persist);
        assert!(!opts.watch);
    }

    /// The flags are clap's, so they have to be given before the command line
    /// -- one after it is a word of the command, not a flag for us.
    #[test]
    fn a_flag_after_the_command_line_belongs_to_the_command() {
        let opts = options(&["--", "cargo", "run", "--no-watch"]);
        assert_eq!(opts.cmd_line.as_deref(), Some("cargo run --no-watch"));
        assert!(opts.watch);
    }

    #[test]
    fn args_are_a_valid_clap_command() {
        use clap::CommandFactory;
        Args::command().debug_assert();
    }
}
