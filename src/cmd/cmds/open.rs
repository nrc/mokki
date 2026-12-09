use crate::session::joined;
use std::{fs, path::Path};

use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::{ParsedArg, ParsedArgKind},
        cmds::{file_args, same_file, typed as typed_text, typed_path},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn open() -> Self {
        Command {
            name: "open",
            aliases: &[],
            help: "Open one or more files containing log data.

`FILE`: a path; use quotes for a path with escapes.

If currently reading process output, will switch to only reading from files.
",
            signature: "open FILE+",
            // Which files are read is not something to walk back through: the
            // frames are what was shown, and they are shown from whatever the
            // session is reading now.
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: open,
            complete_arg,
        }
    }
}

/// The files and directories the typed path could be finished as, read from
/// the directory it is in. A directory is finished with its `/` and no space,
/// so that the next tab goes on into it; that keeps it quoted, and a quoted
/// argument at the end of the line is still the one being typed.
///
/// A name starting with `.` is offered only once the `.` has been typed, as a
/// shell does.
fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    _index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let typed = match arg.map(|a| &a.kind) {
        None => "",
        Some(ParsedArgKind::Atom(a)) => a.text.as_str(),
        Some(_) => return Completion::None,
    };
    let (dir, start) = match typed.rfind('/') {
        Some(i) => typed.split_at(i + 1),
        None => ("", typed),
    };
    let Ok(entries) = fs::read_dir(if dir.is_empty() { "." } else { dir }) else {
        return Completion::None;
    };

    let mut found: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !name.starts_with(start) || (name.starts_with('.') && !start.starts_with('.')) {
                return None;
            }
            let path = format!("{dir}{name}");
            Some(match entry.path().is_dir() {
                true => typed_text(&format!("{path}/")),
                false => format!("{} ", typed_path(Path::new(&path))),
            })
        })
        .collect();
    found.sort();
    found.into()
}

fn open(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let paths = file_args(&args, "open")?;

    // The files already open are kept; a command's output is given up, since
    // there is no reading the two together.
    let (mut files, replaced) = match session.input() {
        InputSource::Files(files) => (files.clone(), None),
        InputSource::None => (Vec::new(), None),
        InputSource::CommandLine(line, _) => (Vec::new(), Some(line.clone())),
    };

    // Every problem with the line rather than the first, so that a line
    // naming two missing files is not typed three times.
    let mut problems = Vec::new();
    for path in &paths {
        let shown = path.display();
        // Checked against the files named earlier in the line too, which are
        // in `files` by now: a file named twice would be read twice.
        if files.iter().any(|f| same_file(f, path)) {
            problems.push(format!("`{shown}` is already open"));
            continue;
        }
        // Checked here, where the line can still be turned down, rather than
        // left to the read: a file which is not there would be an input the
        // session could never show anything from.
        match fs::metadata(path) {
            Ok(metadata) if metadata.is_file() => files.push(path.clone()),
            Ok(_) => problems.push(format!("`{shown}` is not a file")),
            Err(e) => problems.push(format!("`{shown}` could not be opened: {e}")),
        }
    }
    if !problems.is_empty() {
        return Err(UserError::Other(problems.join("; ")));
    }

    // Before the files are read, so that a problem reading them is said over
    // it.
    session.view_state.status.set_message(match replaced {
        None => format!("Opened {}", joined(paths.iter().map(|p| p.display()), ", ")),
        Some(line) => format!(
            "Opened {} in place of `{line}`",
            joined(paths.iter().map(|p| p.display()), ", ")
        ),
    });
    session.switch_input(InputSource::Files(files));

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::TempDir;
    use crate::cmd::cmds::exec;

    /// `open` with `args` in a session reading `source`: what the session is
    /// reading afterwards, and what the line says in the status bar.
    ///
    /// Taken out of the session, which is not `Debug` -- it holds the side
    /// bar -- and so cannot be `unwrap_err`ed.
    fn open(source: InputSource, args: &str) -> Result<(InputSource, String), UserError> {
        let mut session = Session::new(source, Model::new(), None);
        exec(&mut session, &Command::open(), args)?;
        Ok((session.input().clone(), session.view_state.status.message()))
    }

    /// The line quoting `paths`, as they have to be typed.
    fn line(paths: &[&PathBuf]) -> String {
        paths
            .iter()
            .map(|p| format!("'{}'", p.display()))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// What tab offers for `typed`, the path being typed.
    fn completed(typed: &str) -> Completion {
        let arg = crate::cmd::args::parse_args(&crate::cmd::quote(typed, '\''))
            .unwrap()
            .pop()
            .map(|a| ParsedArg { closed: false, ..a });
        complete_arg(&Model::new(), &InputSource::None, &[], 0, arg.as_ref())
    }

    #[test]
    fn open_is_completed_with_the_files_in_the_typed_directory() {
        let dir = TempDir::new();
        dir.write("a.log", "");
        dir.write("b.log", "");
        dir.write(".hidden", "");
        std::fs::create_dir(dir.path("logs")).unwrap();
        let root = dir.path("").display().to_string();

        // A directory keeps its quote open-ended with no space, so the next
        // tab goes on into it; a hidden file waits for its `.`.
        assert_eq!(
            completed(&root).suggestions(),
            [
                format!("'{root}a.log' "),
                format!("'{root}b.log' "),
                format!("'{root}logs/'"),
            ]
        );
        assert_eq!(
            completed(&format!("{root}a")).suggestions(),
            [format!("'{root}a.log' ")]
        );
        assert_eq!(
            completed(&format!("{root}.")).suggestions(),
            [format!("'{root}.hidden' ")]
        );
        assert_eq!(completed(&format!("{root}x")), Completion::None);
    }

    #[test]
    fn open_adds_the_files_to_those_already_open() {
        let dir = TempDir::new();
        let (a, b, c) = (
            dir.write("a.log", ""),
            dir.write("b.log", ""),
            dir.write("c.log", ""),
        );

        let (input, message) = open(InputSource::Files(vec![a.clone()]), &line(&[&b, &c])).unwrap();
        assert_eq!(input, InputSource::Files(vec![a, b.clone(), c.clone()]));
        assert_eq!(message, format!("Opened {}, {}", b.display(), c.display()));
    }

    #[test]
    fn open_with_nothing_read_yet_reads_the_files() {
        let dir = TempDir::new();
        let a = dir.write("a.log", "");

        let (input, message) = open(InputSource::None, &line(&[&a])).unwrap();
        assert_eq!(input, InputSource::Files(vec![a.clone()]));
        assert_eq!(message, format!("Opened {}", a.display()));
    }

    #[test]
    fn open_gives_up_a_command_line_for_the_files() {
        // A command's output and a set of files cannot be read together, so
        // the command goes -- and the message says so, since the user did not
        // ask for it by name.
        let dir = TempDir::new();
        let a = dir.write("a.log", "");

        let (input, message) = open(
            InputSource::CommandLine("cargo run".to_owned(), None),
            &line(&[&a]),
        )
        .unwrap();
        assert_eq!(input, InputSource::Files(vec![a.clone()]));
        assert_eq!(
            message,
            format!("Opened {} in place of `cargo run`", a.display())
        );
    }

    #[test]
    fn open_with_no_files_is_an_error() {
        let e = open(InputSource::None, "").unwrap_err();
        assert_eq!(
            e,
            UserError::Other("Expected one or more files to open".to_owned())
        );
    }

    #[test]
    fn a_file_which_is_not_there_is_an_error_and_opens_nothing() {
        // Nothing is opened, not even the file which is there: a line which
        // does not run changes nothing.
        let dir = TempDir::new();
        let a = dir.write("a.log", "");
        let missing = dir.0.join("missing.log");

        let e = open(InputSource::None, &line(&[&a, &missing])).unwrap_err();
        assert!(
            e.message()
                .starts_with(&format!("`{}` could not be opened", missing.display())),
            "{e}"
        );
    }

    #[test]
    fn every_file_which_cannot_be_opened_is_reported() {
        let dir = TempDir::new();
        let (one, two) = (dir.0.join("one.log"), dir.0.join("two.log"));

        let e = open(InputSource::None, &line(&[&one, &two])).unwrap_err();
        assert!(e.message().contains("one.log"), "{e}");
        assert!(e.message().contains("two.log"), "{e}");
    }

    #[test]
    fn a_directory_is_not_a_file_to_open() {
        let dir = TempDir::new();
        let e = open(InputSource::None, &line(&[&dir.0])).unwrap_err();
        assert_eq!(e.message(), format!("`{}` is not a file", dir.0.display()));
    }

    #[test]
    fn a_file_which_is_already_open_is_an_error() {
        // It would be read twice, and every event in it shown twice.
        let dir = TempDir::new();
        let a = dir.write("a.log", "");

        let e = open(InputSource::Files(vec![a.clone()]), &line(&[&a])).unwrap_err();
        assert_eq!(e.message(), format!("`{}` is already open", a.display()));

        // However it is spelled: the same file by another path is still the
        // same file.
        let dotted = dir.0.join(".").join("a.log");
        let e = open(InputSource::Files(vec![a.clone()]), &line(&[&dotted])).unwrap_err();
        assert!(e.message().ends_with("is already open"), "{e}");
    }

    #[test]
    fn a_file_named_twice_in_one_line_is_an_error() {
        let dir = TempDir::new();
        let a = dir.write("a.log", "");

        let e = open(InputSource::None, &line(&[&a, &a])).unwrap_err();
        assert_eq!(e.message(), format!("`{}` is already open", a.display()));
    }

    #[test]
    fn a_file_is_a_word_or_a_quoted_string() {
        // A group names no file; a bare word does, as long as it is one --
        // `a.log` is, where `logs/a.log` has to be quoted to parse at all.
        let e = open(InputSource::None, "(a b)").unwrap_err();
        assert_eq!(e.message(), "Expected the name of a file to open");
        let e = open(InputSource::None, "''").unwrap_err();
        assert_eq!(e.message(), "Expected the name of a file to open");
    }
}
