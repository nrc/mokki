use std::path::PathBuf;

use crate::session::joined;
use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{placeholder_arg, stdout::show_output},
    },
    data::model::Model,
    input::{CommandInput, InputSource},
    session::{Completion, Session},
};

impl Command {
    pub const fn run() -> Self {
        Command {
            name: "run",
            aliases: &[],
            help: "Run a command and read the events it logs, in place of the current input.

`DIR`: the working directory for the command, defaults to the current directory.
`COMMAND`: the command line to run, passed to `sh -c`. Quote anything which is not a plain word, such as `-`, `.`, `/` or `$`: `run cargo run '--bin server'`. The quotes are taken off before the line is run, so quote the whole line to give the shell quotes of its own: `run \"echo 'a b'\"`.

Stops reading the files or command currently being read, and opens the `stdout` side panel to show what the command prints.
",
            signature: "run [dir: DIR] COMMAND",
            // Which input is read is not something to walk back through, as
            // for `open`.
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: run,
            complete_arg,
        }
    }
}

fn run(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let (dir, args) = match args.split_first() {
        Some((
            ParsedArg {
                kind: ParsedArgKind::Pair(pair),
                ..
            },
            rest,
        )) if pair.name() == "dir" => (Some(PathBuf::from(pair.value())), rest),
        _ => (None, &args[..]),
    };
    let line = command_line(args)?;
    let replaced = match session.input() {
        InputSource::None => String::new(),
        InputSource::Files(files) => format!(
            " in place of {}",
            joined(files.iter().map(|p| p.display()), ", ")
        ),
        InputSource::CommandLine(old, _) => format!(" in place of `{old}`"),
    };
    start_command(session, line, dir, |line, pid| {
        format!("Running `{line}` (pid {pid}){replaced}")
    })
}

/// Start `line`, in `dir` if one is given, and read it in place of the
/// session's input, for `run` and `refresh`, opening the side bar which shows what it prints and saying
/// `message` -- given the line and its pid -- in the status bar.
///
/// Started before anything else is touched, since this is where the line can
/// still be turned down: a command which cannot be started leaves the session
/// reading what it was.
pub(super) fn start_command(
    session: &mut Session,
    line: String,
    dir: Option<PathBuf>,
    message: impl FnOnce(&str, u32) -> String,
) -> Result<(), UserError> {
    let input = CommandInput::with_output(
        line.clone(),
        dir.as_deref(),
        session.command_output().clone(),
    )
    .map_err(|e| match &dir {
        Some(dir) => UserError::Other(format!(
            "`{line}` could not be run in `{}`: {e}",
            dir.display()
        )),
        None => UserError::Other(format!("`{line}` could not be run: {e}")),
    })?;

    // Before the message is set, since the first side bar opened puts a hint
    // in the status bar which would be said over it.
    show_output(session, None, false);
    session
        .view_state
        .status
        .set_message(message(&line, input.pid()));
    session.run_command(line, dir, input);

    Ok(())
}

/// The command line the arguments spell out: the text of each, a space between
/// two which were typed apart and nothing between two which touched.
///
/// The words are put back together rather than the line taken as it was typed,
/// because the line has already been read as arguments by the time a command
/// sees it -- and the words it is split into are not always the ones the shell
/// would split it into: `RUST_LOG=debug` is three atoms, and is only the one
/// word to the shell if nothing is put between them.
///
/// A quoted atom is its text without the quotes, which are there to get
/// characters past the argument parser rather than to the shell.
fn command_line(args: &[ParsedArg]) -> Result<String, UserError> {
    let mut line = String::new();
    // Where the last atom ended in the typed line, closing quote and all.
    let mut end = None;
    for arg in args {
        let ParsedArgKind::Atom(Atom {
            text,
            quoted,
            position,
            width,
        }) = &arg.kind
        else {
            return Err(arg.error(format!(
                "Expected a word of the command line: found {arg}; quote it to run it as it is"
            )));
        };

        // The quotes are part of what was typed, so they are counted in
        // saying whether two atoms touched: `'a'b` is one word.
        let quotes = u32::from(*quoted);
        let start = position - quotes;
        if end.is_some_and(|end| end != start) {
            line.push(' ');
        }
        line.push_str(text);
        end = Some(position + u32::from(*width) + quotes);
    }

    if line.trim().is_empty() {
        return Err(UserError::Other(
            "Expected a command line to run".to_owned(),
        ));
    }
    Ok(line)
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    placeholder_arg(index, arg, "<COMMAND>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::{args::parse_args, cmds::exec};

    /// The command line `args` spell out, as `run` would run it.
    fn line(args: &str) -> Result<String, UserError> {
        command_line(&parse_args(args).unwrap())
    }

    /// `run` with `args` in a session reading `source`: what the session is
    /// reading afterwards, and what the status bar says.
    ///
    /// Taken out of the session, which is not `Debug` and so cannot be
    /// `unwrap_err`ed.
    fn run(source: InputSource, args: &str) -> Result<(InputSource, String), UserError> {
        let mut session = Session::new(source, Model::new(), None);
        exec(&mut session, &Command::run(), args)?;
        Ok((
            session.input().clone(),
            without_pid(&session.view_state.status.message()),
        ))
    }

    /// `message` with the pid in it, which is new on every run, put as `N`.
    fn without_pid(message: &str) -> String {
        let (before, after) = message.split_once("(pid ").expect("a pid is said");
        let digits = after.find(|c: char| !c.is_ascii_digit()).unwrap();
        assert!(digits > 0, "{message}");
        format!("{before}(pid N{}", &after[digits..])
    }

    #[test]
    fn the_words_of_the_argument_are_the_command_line() {
        assert_eq!(line("cargo run").unwrap(), "cargo run");
        // However far apart they were typed: what the shell sees is the words.
        assert_eq!(line("cargo    run").unwrap(), "cargo run");
        assert_eq!(line("cat a.log | grep x").unwrap(), "cat a.log | grep x");
    }

    #[test]
    fn words_which_touched_are_run_as_one() {
        // The parser splits this into three atoms, and the shell reads it as
        // one word only if nothing is put between them.
        assert_eq!(
            line("RUST_LOG=debug cargo run").unwrap(),
            "RUST_LOG=debug cargo run"
        );
        // A quoted atom touches by its quotes, which the user typed.
        assert_eq!(line("'a'b").unwrap(), "ab");
        assert_eq!(line("a'b' c").unwrap(), "ab c");
        assert_eq!(line("'a' 'b'").unwrap(), "a b");
    }

    #[test]
    fn a_quoted_word_is_run_without_its_quotes() {
        // They are there to get a `-` past the argument parser, which would
        // otherwise turn the line down.
        assert_eq!(
            line("cargo run '--bin server'").unwrap(),
            "cargo run --bin server"
        );
        // So a whole line quoted is the whole line, and quotes inside it are
        // the shell's.
        assert_eq!(
            line(r#""echo 'a b' | grep a""#).unwrap(),
            "echo 'a b' | grep a"
        );
    }

    #[test]
    fn nothing_to_run_is_an_error() {
        assert_eq!(
            line("").unwrap_err().message(),
            "Expected a command line to run"
        );
        // A quoted line of nothing, or of spaces, is as empty to the shell.
        assert_eq!(
            line("'  '").unwrap_err().message(),
            "Expected a command line to run"
        );
    }

    #[test]
    fn anything_but_a_word_is_an_error() {
        // A group or a pair has no single spelling to hand the shell; quoting
        // it says which one was meant.
        for args in ["echo (a b)", "echo a: b", "echo f(x)", "echo a::b"] {
            let e = line(args).unwrap_err();
            assert!(
                e.message()
                    .starts_with("Expected a word of the command line"),
                "{args}: {e}"
            );
        }
    }

    #[test]
    fn run_reads_the_command_in_place_of_the_input() {
        let (input, message) = run(InputSource::None, "true").unwrap();
        assert_eq!(input, InputSource::CommandLine("true".to_owned(), None));
        assert_eq!(message, "Running `true` (pid N)");

        // What was read before is named, since the user did not ask for it to
        // go by name.
        let (input, message) = run(
            InputSource::CommandLine("cargo run".to_owned(), None),
            "true",
        )
        .unwrap();
        assert_eq!(input, InputSource::CommandLine("true".to_owned(), None));
        assert_eq!(message, "Running `true` (pid N) in place of `cargo run`");

        let (_, message) = run(InputSource::Files(vec!["a.log".into()]), "true").unwrap();
        assert_eq!(message, "Running `true` (pid N) in place of a.log");
    }

    #[test]
    fn run_shows_both_pipes_of_the_output() {
        // Whatever side bar was open -- `stdout` showing only one pipe,
        // included -- since the command is new and all of it is worth seeing.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        exec(&mut session, &Command::run(), "true").unwrap();
        exec(&mut session, &Command::stdout(), "err").unwrap();
        exec(&mut session, &Command::run(), "true").unwrap();

        let side_bar = session.view_state.side_bar.as_ref().expect("a side bar");
        assert_eq!(side_bar.command(), "stdout");
        assert!(
            side_bar.title().starts_with("stdout and stderr"),
            "{}",
            side_bar.title()
        );
        // The first side bar opened puts a hint in the status bar, which must
        // not be said over what was run.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        exec(&mut session, &Command::run(), "true").unwrap();
        assert!(
            session
                .view_state
                .status
                .message()
                .starts_with("Running `true`"),
            "{}",
            session.view_state.status.message()
        );
    }

    #[test]
    fn a_leading_dir_pair_is_where_the_command_runs() {
        let dir = crate::TempDir::new();
        let path = dir.0.canonicalize().unwrap();
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let args = format!("dir: '{}' pwd", path.display());
        exec(&mut session, &Command::run(), &args).unwrap();
        assert_eq!(
            session.input(),
            &InputSource::CommandLine("pwd".to_owned(), Some(path.clone()))
        );

        let output = session.command_output().clone();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while output.lock().lines().next().is_none() {
            assert!(std::time::Instant::now() < deadline, "nothing printed");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let printed: Vec<_> = output.lock().lines().map(|(_, l)| l.to_owned()).collect();
        assert_eq!(printed, [path.display().to_string()]);
    }

    #[test]
    fn a_dir_which_is_not_there_is_said() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let e = exec(&mut session, &Command::run(), "dir: '/no/such/dir' true").unwrap_err();
        assert!(
            e.message()
                .starts_with("`true` could not be run in `/no/such/dir`"),
            "{e}"
        );
        assert_eq!(session.input(), &InputSource::None);
    }

    #[test]
    fn a_line_which_does_not_run_leaves_the_input_alone() {
        let mut session = Session::new(
            InputSource::CommandLine("cargo run".to_owned(), None),
            Model::new(),
            None,
        );
        assert!(exec(&mut session, &Command::run(), "").is_err());
        assert_eq!(
            session.input(),
            &InputSource::CommandLine("cargo run".to_owned(), None)
        );
        assert!(session.view_state.side_bar.is_none());
    }
}
