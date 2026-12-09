use crate::session::joined;
use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::{ParsedArg, ParsedArgKind},
        cmds::{ALL, file_args, same_file, typed_path},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn close() -> Self {
        Command {
            name: "close",
            aliases: &[],
            help: "Close one or more files.

Files will no longer be watched, and their events will be removed.

`FILE`: the path of a file to close; use quotes for a path with escapes. Use `all` to close all open files.
",
            signature: "close (FILE+ | all)",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: close,
            complete_arg,
        }
    }
}

fn close(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    // Read before the input is looked at, so that a line with nothing in it
    // is told what it is missing whatever there is to close.
    let is_all = |a: &ParsedArg| a.unquoted() == Some(ALL);
    let all = matches!(args.as_slice(), [arg] if is_all(arg));
    let paths = if all {
        Vec::new()
    } else {
        file_args(&args, "close")?
    };
    // Among other files, `all` is ambiguous: every file, or one called `all`.
    // A file of that name is closed by quoting it.
    if args.len() > 1 && args.iter().any(is_all) {
        return Err(UserError::Other(format!(
            "`{ALL}` closes every file, so it goes on its own; quote it to close a file called {ALL}"
        )));
    }

    let mut files = match session.input() {
        InputSource::Files(files) => files.clone(),
        InputSource::None => return Err(UserError::Other("No files are open".to_owned())),
        InputSource::CommandLine(line, _) => {
            return Err(UserError::Other(format!(
                "The input is the output of `{line}`, not files, so there is nothing to close"
            )));
        }
    };

    let closed = if all {
        std::mem::take(&mut files)
    } else {
        // Every file which is not open rather than the first, as `open` does.
        let mut problems = Vec::new();
        for path in &paths {
            match files.iter().position(|f| same_file(f, path)) {
                Some(index) => {
                    files.remove(index);
                }
                None => problems.push(format!("`{}` is not open", path.display())),
            }
        }
        if !problems.is_empty() {
            return Err(UserError::Other(problems.join("; ")));
        }
        paths
    };

    // Nothing left open is nothing to read, rather than an empty list of
    // files: the status bar says so the way it does for a session started
    // with no input at all.
    session.view_state.status.set_message(format!(
        "Closed {}",
        joined(closed.iter().map(|p| p.display()), ", ")
    ));
    session.switch_input(match files.is_empty() {
        true => InputSource::None,
        false => InputSource::Files(files),
    });

    Ok(())
}

/// The files which are open and not yet named, as they have to be typed,
/// starting with whatever has been typed of one; and `all` in the first place.
fn complete_arg(
    _model: &Model,
    input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let InputSource::Files(files) = input else {
        return Completion::None;
    };
    let (typed, quoted) = match arg.map(|a| &a.kind) {
        None => ("", false),
        Some(ParsedArgKind::Atom(a)) => (a.text.as_str(), a.quoted),
        Some(_) => return Completion::None,
    };
    // `all` goes on its own, and nothing goes after it.
    if before.iter().any(|a| a.unquoted() == Some(ALL)) {
        return Completion::None;
    }
    let named = file_args(before, "close").unwrap_or_default();

    let all = (index == 0 && !quoted && ALL.starts_with(typed)).then(|| format!("{ALL} "));
    files
        .iter()
        .filter(|f| f.display().to_string().starts_with(typed))
        .filter(|f| !named.iter().any(|n| same_file(f, n)))
        .map(|f| format!("{} ", typed_path(f)))
        .chain(all)
        .collect::<Vec<_>>()
        .into()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::TempDir;
    use crate::cmd::{args::parse_args, cmds::exec};

    /// Files named but not made: what is open is what the session was told
    /// to read, whether or not there was anything there to read.
    fn files(names: &[&str]) -> InputSource {
        InputSource::Files(names.iter().map(PathBuf::from).collect())
    }

    /// `close` with `args` in a session reading `source`: what the session is
    /// reading afterwards, and what the line says in the status bar.
    ///
    /// Taken out of the session, which is not `Debug` -- it holds the side
    /// bar -- and so cannot be `unwrap_err`ed.
    fn close(source: InputSource, args: &str) -> Result<(InputSource, String), UserError> {
        let mut session = Session::new(source, Model::new(), None);
        exec(&mut session, &Command::close(), args)?;
        Ok((session.input().clone(), session.view_state.status.message()))
    }

    #[test]
    fn close_leaves_the_other_files_open() {
        // Files which are there, since the ones left open are read again, and
        // one which could not be read would be said over what `close` says.
        let dir = TempDir::new();
        let (a, b, c) = (
            dir.write("a.log", ""),
            dir.write("b.log", ""),
            dir.write("c.log", ""),
        );
        let source = InputSource::Files(vec![a.clone(), b.clone(), c.clone()]);

        let args = format!("'{}' '{}'", a.display(), c.display());
        let (input, message) = close(source, &args).unwrap();
        assert_eq!(input, InputSource::Files(vec![b]));
        assert_eq!(message, format!("Closed {}, {}", a.display(), c.display()));
    }

    #[test]
    fn closing_the_last_file_leaves_nothing_to_read() {
        // Nothing rather than no files: the two are the same to read, and the
        // status bar names nothing as it would a session started on nothing.
        let (input, _) = close(files(&["a.log"]), "a.log").unwrap();
        assert_eq!(input, InputSource::None);
    }

    #[test]
    fn a_path_is_closed_by_quoting_it() {
        let (input, _) = close(files(&["logs/a.log", "b.log"]), "'logs/a.log'").unwrap();
        assert_eq!(input, files(&["b.log"]));
    }

    #[test]
    fn close_all_closes_every_file() {
        let (input, message) = close(files(&["a.log", "b.log"]), "all").unwrap();
        assert_eq!(input, InputSource::None);
        assert_eq!(message, "Closed a.log, b.log");
    }

    #[test]
    fn a_quoted_all_is_a_file_called_all() {
        // What the quotes are for: a file of that name is still one which can
        // be closed.
        let (input, _) = close(files(&["all", "b.log"]), "'all'").unwrap();
        assert_eq!(input, files(&["b.log"]));

        let e = close(files(&["a.log"]), "'all'").unwrap_err();
        assert_eq!(e.message(), "`all` is not open");
    }

    #[test]
    fn only_the_whole_word_all_closes_every_file() {
        // A prefix of it is not it, the way a prefix of a command name is.
        let e = close(files(&["a.log"]), "a").unwrap_err();
        assert_eq!(e.message(), "`a` is not open");
        let e = close(files(&["a.log"]), "al").unwrap_err();
        assert_eq!(e.message(), "`al` is not open");
    }

    #[test]
    fn all_among_other_files_is_an_error() {
        // It could be every file or a file called `all`, and the two close
        // very different amounts.
        let e = close(files(&["a.log", "all"]), "a.log all").unwrap_err();
        assert!(e.message().starts_with("`all` closes every file"), "{e}");
    }

    #[test]
    fn close_with_no_files_is_an_error() {
        let e = close(files(&["a.log"]), "").unwrap_err();
        assert_eq!(e.message(), "Expected one or more files to close");
    }

    #[test]
    fn a_file_which_is_not_open_is_an_error_and_closes_nothing() {
        // Every one of them is reported, and the file which is open is left
        // open: a line which does not run changes nothing.
        let e = close(files(&["a.log"]), "a.log b.log c.log").unwrap_err();
        assert_eq!(e.message(), "`b.log` is not open; `c.log` is not open");
    }

    #[test]
    fn a_file_named_twice_is_not_open_the_second_time() {
        let e = close(files(&["a.log", "b.log"]), "a.log a.log").unwrap_err();
        assert_eq!(e.message(), "`a.log` is not open");
    }

    #[test]
    fn a_command_line_has_no_files_to_close() {
        let e = close(
            InputSource::CommandLine("cargo run".to_owned(), None),
            "all",
        )
        .unwrap_err();
        assert!(e.message().contains("`cargo run`"), "{e}");
        let e = close(
            InputSource::CommandLine("cargo run".to_owned(), None),
            "a.log",
        )
        .unwrap_err();
        assert!(e.message().contains("nothing to close"), "{e}");
    }

    #[test]
    fn nothing_open_has_nothing_to_close() {
        let e = close(InputSource::None, "all").unwrap_err();
        assert_eq!(e.message(), "No files are open");
    }

    /// What tab offers for the argument `typed` has begun, with `source` open.
    fn completed(source: &InputSource, typed: &str) -> Completion {
        let args = parse_args(typed).unwrap();
        // A word at the end of the line is still being typed, which is the
        // argument a completion finishes; parsing a finished line closes it.
        let arg = args
            .last()
            .cloned()
            .map(|a| ParsedArg { closed: false, ..a });
        let before = &args[..args.len().saturating_sub(1)];
        complete_arg(&Model::new(), source, before, before.len(), arg.as_ref())
    }

    #[test]
    fn close_is_completed_with_the_files_which_are_open() {
        let source = files(&["a.log", "ab.log", "b.log"]);
        assert_eq!(
            completed(&source, "").suggestions(),
            ["a.log ", "ab.log ", "b.log ", "all "]
        );
        assert_eq!(
            completed(&source, "a").suggestions(),
            ["a.log ", "ab.log ", "all "]
        );
        assert_eq!(completed(&source, "c"), Completion::None);
    }

    #[test]
    fn a_file_already_named_is_not_offered_again() {
        // Closing it twice is an error, and `all` goes on its own.
        let source = files(&["a.log", "ab.log", "b.log"]);
        assert_eq!(completed(&source, "a.log a").suggestions(), ["ab.log "]);
        assert_eq!(completed(&source, "all a"), Completion::None);
    }

    #[test]
    fn a_file_which_has_to_be_quoted_is_offered_quoted() {
        // It could not be typed any other way: the `/` would not parse, and a
        // bare `all` would close everything.
        let source = files(&["logs/a.log", "all", "it's.log"]);
        assert_eq!(
            completed(&source, "").suggestions(),
            ["'logs/a.log' ", "'all' ", "\"it's.log\" ", "all "]
        );
    }

    #[test]
    fn nothing_is_offered_when_no_files_are_open() {
        assert_eq!(completed(&InputSource::None, ""), Completion::None);
        assert_eq!(
            completed(&InputSource::CommandLine("cargo run".to_owned(), None), ""),
            Completion::None
        );
    }
}
