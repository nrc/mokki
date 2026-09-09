use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use super::Input;
use crate::Error;
use crate::json::Event;
use crate::unless_errors;

/// Reads events from a fixed set of files, merged into a single sequence.
///
/// The whole of every file is held in memory. [`refresh`](Input::refresh)
/// rereads them from scratch, keeping the read position so events already
/// handed out by [`next_event`](Input::next_event) are not replayed; a file
/// that has grown since the last refresh therefore yields just its new events.
pub struct FileInput {
    paths: Vec<PathBuf>,
    events: Vec<Event>,
    next: usize,
}

impl FileInput {
    /// Opens and reads every path, in order.
    ///
    /// Files that cannot be read, and lines that are not tracing events, are
    /// reported in the error; the events that *were* read are kept, so a
    /// caller that wants to carry on despite the errors can use [`new_lossy`].
    ///
    /// [`new_lossy`]: FileInput::new_lossy
    pub fn new(paths: Vec<PathBuf>) -> Result<FileInput, Error> {
        let (input, errors) = FileInput::new_lossy(paths);
        unless_errors(input, errors)
    }

    /// Like [`new`](FileInput::new), but hands back the input alongside any
    /// errors rather than discarding it.
    pub fn new_lossy(paths: Vec<PathBuf>) -> (FileInput, Vec<Error>) {
        let mut input = FileInput {
            paths,
            events: Vec::new(),
            next: 0,
        };
        let errors = input.reread();
        (input, errors)
    }

    pub fn paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Every event read so far, including those already handed out.
    ///
    /// Named to avoid colliding with [`Input::events`], which consumes the
    /// input; a by-value receiver would win method resolution over this one.
    pub fn all_events(&self) -> &[Event] {
        &self.events
    }

    /// Rebuilds `events` from the files on disk, returning any problems.
    fn reread(&mut self) -> Vec<Error> {
        let mut events = Vec::new();
        let mut errors = Vec::new();

        for path in &self.paths {
            match fs::read_to_string(path) {
                Ok(contents) => parse_file(path, &contents, &mut events, &mut errors),
                Err(e) => errors.push((e, path.display().to_string()).into()),
            }
        }

        self.events = events;
        // A file may have been truncated or rotated since the last read.
        self.next = self.next.min(self.events.len());
        errors
    }
}

/// Parses one file's contents as newline-delimited JSON, which is what
/// `tracing_subscriber`'s JSON formatter writes.
fn parse_file(path: &Path, contents: &str, events: &mut Vec<Event>, errors: &mut Vec<Error>) {
    for (i, line) in contents.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }

        let line_number = i + 1;
        match serde_json::from_str::<Event>(line) {
            Ok(event) if event.is_event_like() => events.push(event),
            Ok(_) => errors.push(Error::Json(
                path.display().to_string(),
                line_number,
                "JSON object is not a tracing event".to_owned(),
            )),
            Err(e) => errors.push(Error::Json(
                path.display().to_string(),
                line_number,
                e.to_string(),
            )),
        }
    }
}

impl Input for FileInput {
    fn refresh(&mut self) -> Result<(), Error> {
        unless_errors((), self.reread())
    }

    fn next_event(&mut self) -> Option<Event> {
        let event = self.events.get(self.next)?.clone();
        self.next += 1;
        Some(event)
    }
}

impl fmt::Display for FileInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, path) in self.paths.iter().enumerate() {
            if i > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{}", path.display())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    const LINES: &str = concat!(
        r#"{"timestamp":"2026-08-24T07:04:38.360761Z","level":"INFO","fields":{"message":"one"}}"#,
        "\n",
        r#"{"timestamp":"2026-08-24T07:04:38.361148Z","level":"WARN","fields":{"message":"two"}}"#,
        "\n",
    );

    /// The messages of the problems one refresh reported.
    ///
    /// A refresh gathers every problem before it returns, so it fails with an
    /// [`Error::Multiple`] even when only one file went wrong.
    fn messages(error: Error) -> Vec<String> {
        let Error::Multiple(errors) = error else {
            panic!("a refresh reports its problems together: {error:?}");
        };
        errors.iter().map(Error::to_string).collect()
    }

    /// A directory of this test's own, removed when it goes out of scope.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("sawmill-file-test-{}-{n}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn write(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn merges_files_in_order() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);
        let b = dir.write(
            "b.log",
            &format!("{}\n", r#"{"level":"ERROR","fields":{"message":"three"}}"#),
        );

        let mut input = FileInput::new(vec![a, b]).unwrap();

        let messages: Vec<String> = std::iter::from_fn(|| input.next_event())
            .map(|e| e.message().unwrap().to_owned())
            .collect();
        assert_eq!(messages, ["one", "two", "three"]);
        assert!(input.next_event().is_none());
    }

    #[test]
    fn display_lists_filenames() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);
        let b = dir.write("b.log", "");

        let input = FileInput::new(vec![a.clone(), b.clone()]).unwrap();
        assert_eq!(
            input.to_string(),
            format!("{}, {}", a.display(), b.display())
        );
    }

    #[test]
    fn refresh_yields_only_appended_events() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        assert_eq!(input.next_event().unwrap().message(), Some("two"));
        assert!(input.next_event().is_none());

        let appended = format!(
            "{LINES}{}\n",
            r#"{"level":"INFO","fields":{"message":"three"}}"#
        );
        fs::write(&a, appended).unwrap();
        input.refresh().unwrap();

        // The first two were already handed out, so only the new one comes back.
        assert_eq!(input.next_event().unwrap().message(), Some("three"));
        assert!(input.next_event().is_none());
        assert_eq!(input.all_events().len(), 3);
    }

    #[test]
    fn truncation_does_not_panic() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        while input.next_event().is_some() {}

        fs::write(&a, "").unwrap();
        input.refresh().unwrap();
        assert!(input.next_event().is_none());
    }

    #[test]
    fn missing_file_is_reported_and_others_still_read() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);
        let missing = dir.0.join("nope.log");

        let (mut input, errors) = FileInput::new_lossy(vec![a, missing.clone()]);
        assert_eq!(errors.len(), 1);
        // Which file it was is the half of the message the reader needs; the
        // other half comes from the operating system.
        let message = errors[0].to_string();
        assert!(
            message.contains(&missing.display().to_string()),
            "{message}"
        );
        // The readable file was still read.
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
    }

    #[test]
    fn bad_lines_are_reported_with_line_numbers() {
        let dir = TempDir::new();
        let a = dir.write(
            "a.log",
            concat!(
                r#"{"level":"INFO","fields":{"message":"one"}}"#,
                "\n",
                "not json at all\n",
                "\n",
                r#"{"foo":1}"#,
                "\n",
            ),
        );

        let (mut input, errors) = FileInput::new_lossy(vec![a]);
        let messages: Vec<String> = errors.iter().map(Error::to_string).collect();
        assert_eq!(messages.len(), 2, "{messages:?}");
        assert!(messages[0].contains(":2:"), "{}", messages[0]);
        // Blank line 3 is skipped, so the non-event object is line 4.
        assert!(messages[1].contains(":4:"), "{}", messages[1]);
        assert!(
            messages[1].contains("not a tracing event"),
            "{}",
            messages[1]
        );

        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        assert!(input.next_event().is_none());
    }

    #[test]
    fn new_rejects_what_new_lossy_tolerates() {
        let dir = TempDir::new();
        let a = dir.write("a.log", "not json\n");
        assert!(FileInput::new(vec![a]).is_err());
    }

    #[test]
    fn paths_are_kept_in_the_order_given() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);
        let b = dir.write("b.log", "");

        let input = FileInput::new(vec![b.clone(), a.clone()]).unwrap();
        assert_eq!(input.paths(), [b, a]);
    }

    #[test]
    fn no_paths_is_an_empty_input() {
        let mut input = FileInput::new(Vec::new()).unwrap();

        assert!(input.paths().is_empty());
        assert!(input.all_events().is_empty());
        assert!(input.next_event().is_none());
        assert_eq!(input.to_string(), "");
        input.refresh().unwrap();
    }

    #[test]
    fn all_events_holds_events_already_handed_out() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a]).unwrap();
        assert_eq!(input.all_events().len(), 2, "read up front, not on demand");

        input.next_event().unwrap();
        assert_eq!(
            input.all_events().len(),
            2,
            "handing an event out does not consume it"
        );
    }

    #[test]
    fn refresh_reports_a_file_that_has_gone_away() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        fs::remove_file(&a).unwrap();

        let errors = messages(input.refresh().unwrap_err());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(
            errors[0].contains(&a.display().to_string()),
            "{}",
            errors[0]
        );
        // The events read before it vanished are gone with it, since a refresh
        // rebuilds from what is on disk.
        assert!(input.all_events().is_empty());
        assert!(input.next_event().is_none());
    }

    #[test]
    fn refresh_reports_a_bad_line_appended_since_the_last_read() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        fs::write(&a, format!("{LINES}not json\n")).unwrap();

        let errors = messages(input.refresh().unwrap_err());
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains(":3:"), "{}", errors[0]);
        // The good lines either side of it are still read.
        assert_eq!(input.all_events().len(), 2);
    }

    #[test]
    fn a_last_line_without_a_newline_is_still_read() {
        let dir = TempDir::new();
        let a = dir.write("a.log", r#"{"level":"INFO","fields":{"message":"one"}}"#);

        let mut input = FileInput::new(vec![a]).unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
    }

    #[test]
    fn a_file_that_is_not_a_file_is_reported() {
        let dir = TempDir::new();
        let (input, errors) = FileInput::new_lossy(vec![dir.0.clone()]);

        assert_eq!(errors.len(), 1);
        let message = errors[0].to_string();
        assert!(message.contains(&dir.0.display().to_string()), "{message}");
        assert!(input.all_events().is_empty());
    }

    #[test]
    fn the_same_file_twice_is_read_twice() {
        // Nothing deduplicates the paths, so the events arrive twice; this
        // pins that down rather than leaving it to chance.
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let input = FileInput::new(vec![a.clone(), a]).unwrap();
        assert_eq!(input.all_events().len(), 4);
    }

    #[test]
    fn events_keep_their_file_order_rather_than_their_timestamps() {
        // `b.log` is timestamped before `a.log`, but the files are merged in
        // the order they were given, not by time.
        let dir = TempDir::new();
        let a = dir.write(
            "a.log",
            &format!(
                "{}\n",
                r#"{"timestamp":"2026-08-24T07:00:09Z","level":"INFO","fields":{"message":"late"}}"#
            ),
        );
        let b = dir.write(
            "b.log",
            &format!(
                "{}\n",
                r#"{"timestamp":"2026-08-24T07:00:01Z","level":"INFO","fields":{"message":"early"}}"#
            ),
        );

        let mut input = FileInput::new(vec![a, b]).unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("late"));
        assert_eq!(input.next_event().unwrap().message(), Some("early"));
    }

    #[test]
    fn refresh_with_nothing_new_yields_nothing() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a]).unwrap();
        while input.next_event().is_some() {}

        // Rereading unchanged files must not replay what was already read.
        input.refresh().unwrap();
        assert!(input.next_event().is_none());
        assert_eq!(input.all_events().len(), 2);
    }

    #[test]
    fn a_truncated_file_that_regrows_yields_its_new_events() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        while input.next_event().is_some() {}

        // Rotated: one shorter file where two events used to be. The read
        // position was clamped to the end of the shorter file, so the events
        // that outlive the truncation point are not replayed.
        fs::write(
            &a,
            format!("{}\n", r#"{"level":"INFO","fields":{"message":"after"}}"#),
        )
        .unwrap();
        input.refresh().unwrap();
        assert!(
            input.next_event().is_none(),
            "the position clamps to the shorter file"
        );
        assert_eq!(input.all_events().len(), 1);

        // As the rotated file fills up again, its events come back from where
        // the clamp left off. Without the clamp the position would still be
        // past the end of the shorter file, and this event would be skipped.
        fs::write(
            &a,
            format!(
                "{}\n{}\n",
                r#"{"level":"INFO","fields":{"message":"after"}}"#,
                r#"{"level":"INFO","fields":{"message":"later"}}"#
            ),
        )
        .unwrap();
        input.refresh().unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("later"));
        assert!(input.next_event().is_none());
    }
}
