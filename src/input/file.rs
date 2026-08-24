use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use super::Input;
use crate::json::Event;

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
    pub fn new(paths: Vec<PathBuf>) -> Result<FileInput, Vec<String>> {
        let (input, errors) = FileInput::new_lossy(paths);
        if errors.is_empty() {
            Ok(input)
        } else {
            Err(errors)
        }
    }

    /// Like [`new`](FileInput::new), but hands back the input alongside any
    /// errors rather than discarding it.
    pub fn new_lossy(paths: Vec<PathBuf>) -> (FileInput, Vec<String>) {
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
    fn reread(&mut self) -> Vec<String> {
        let mut events = Vec::new();
        let mut errors = Vec::new();

        for path in &self.paths {
            match fs::read_to_string(path) {
                Ok(contents) => parse_file(path, &contents, &mut events, &mut errors),
                Err(e) => errors.push(format!("{}: {e}", path.display())),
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
fn parse_file(path: &Path, contents: &str, events: &mut Vec<Event>, errors: &mut Vec<String>) {
    for (i, line) in contents.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }

        let line_number = i + 1;
        match serde_json::from_str::<Event>(line) {
            Ok(event) if event.is_event_like() => events.push(event),
            Ok(_) => errors.push(format!(
                "{}:{line_number}: JSON object is not a tracing event",
                path.display()
            )),
            Err(e) => errors.push(format!("{}:{line_number}: {e}", path.display())),
        }
    }
}

impl Input for FileInput {
    fn refresh(&mut self) -> Result<(), Vec<String>> {
        let errors = self.reread();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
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
        assert!(errors[0].starts_with(&missing.display().to_string()));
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
        assert_eq!(errors.len(), 2);
        assert!(errors[0].contains(":2:"), "{}", errors[0]);
        // Blank line 3 is skipped, so the non-event object is line 4.
        assert!(errors[1].contains(":4:"), "{}", errors[1]);
        assert!(errors[1].contains("not a tracing event"), "{}", errors[1]);

        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        assert!(input.next_event().is_none());
    }

    #[test]
    fn new_rejects_what_new_lossy_tolerates() {
        let dir = TempDir::new();
        let a = dir.write("a.log", "not json\n");
        assert!(FileInput::new(vec![a]).is_err());
    }
}
