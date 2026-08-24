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
