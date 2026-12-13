use std::collections::VecDeque;
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use super::Input;
use crate::Error;
use crate::data::json::Event;
use crate::unless_errors;

/// How much of the end of what was read from a file is kept, to tell a file
/// which has been added to from one which has been written again.
const TAIL: usize = 64;

/// Reads events from a fixed set of files, merged into a single sequence.
///
/// Only what has not yet been handed out is held. [`refresh`](Input::refresh)
/// reads what has been added to each file since the last read; a file which
/// was written again or cut short instead has every file read again from the
/// start, which [`Input::rewritten`] then says.
pub struct FileInput {
    files: Vec<File>,
    events: VecDeque<Event>,
    rewritten: bool,
}

/// How far one file has been read.
#[derive(Default)]
struct File {
    path: PathBuf,
    /// The bytes read, which is where the next read starts.
    read: u64,
    /// The lines read, which is what the next line is numbered from.
    lines: usize,
    /// The last of the bytes read, up to [`TAIL`] of them. A file whose bytes
    /// there are still the same is taken to have only been added to.
    tail: Vec<u8>,
}

impl FileInput {
    /// Opens and reads every path as [`new_lossy`](FileInput::new_lossy)
    /// does, for a test which expects nothing to be wrong with them.
    #[cfg(test)]
    pub fn new(paths: Vec<PathBuf>) -> Result<FileInput, Error> {
        let (input, errors) = FileInput::new_lossy(paths);
        unless_errors(input, errors)
    }

    /// [`read_into`](FileInput::read_into) with the events left to be handed
    /// out, for a test to look at.
    #[cfg(test)]
    pub fn new_lossy(paths: Vec<PathBuf>) -> (FileInput, Vec<Error>) {
        let mut events = VecDeque::new();
        let (mut input, errors) = FileInput::read_into(paths, &mut events);
        input.events = events;
        (input, errors)
    }

    /// Opens and reads every path, in order, putting the events onto `events`.
    ///
    /// Straight there rather than by way of [`Input::next_event`], since
    /// holding every [`Event`] of a log at once takes some ten times the
    /// memory of the log itself.
    ///
    /// Files that cannot be read, and lines that are not tracing events, are
    /// handed back as errors beside everything which could be read.
    pub fn read_into(
        paths: Vec<PathBuf>,
        events: &mut impl Extend<Event>,
    ) -> (FileInput, Vec<Error>) {
        let mut input = FileInput {
            files: paths
                .into_iter()
                .map(|path| File {
                    path,
                    ..File::default()
                })
                .collect(),
            events: VecDeque::new(),
            rewritten: false,
        };
        let mut errors = Vec::new();
        for file in &mut input.files {
            // Nothing read yet, so nothing can have been written again.
            let _ = file.read_more(events, &mut errors);
        }
        (input, errors)
    }

    #[cfg(test)]
    fn paths(&self) -> Vec<&Path> {
        self.files.iter().map(|f| f.path.as_path()).collect()
    }
}

impl File {
    /// Read what has been added to the file since the last read, onto
    /// `events`. `false` if it has not only been added to, but cut short or
    /// written again -- or is no longer there to say -- and nothing was read.
    fn read_more(&mut self, events: &mut impl Extend<Event>, errors: &mut Vec<Error>) -> bool {
        let name = || self.path.display().to_string();
        let added = match self.added() {
            Ok(Some(added)) => added,
            Ok(None) => return false,
            Err(e) => {
                errors.push((e, name()).into());
                // With nothing read from it, there is nothing to have lost.
                return self.read == 0;
            }
        };
        // A last line with no newline yet may still be being written, so it
        // is read only once it is whole -- or once it reads as an event
        // anyway, which a line cut short in the middle never does. Split
        // before it is read as UTF-8, since it can be cut short in the middle
        // of a character too.
        let mut consumed = added
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |end| end + 1);
        let whole = String::from_utf8_lossy(&added[..consumed]);
        let rest = String::from_utf8_lossy(&added[consumed..]);
        // What was left off the end the last time it read as an event has its
        // newline at the front of this read, which is no line of its own.
        let whole = match self.tail.last() {
            Some(b'\n') | None => &whole,
            Some(_) => whole.strip_prefix('\n').unwrap_or(&whole),
        };
        for line in whole.lines() {
            self.lines += 1;
            parse_line(&self.path, self.lines, line, events, errors);
        }
        if !rest.trim().is_empty() {
            match parse(&rest) {
                Ok(event) => {
                    self.lines += 1;
                    events.extend([event]);
                    consumed = added.len();
                }
                Err(e) => errors.push(Error::Json(name(), self.lines + 1, e)),
            }
        }

        let consumed = &added[..consumed];
        self.read += consumed.len() as u64;
        self.tail
            .extend_from_slice(&consumed[consumed.len().saturating_sub(TAIL)..]);
        let excess = self.tail.len().saturating_sub(TAIL);
        self.tail.drain(..excess);
        true
    }

    /// The bytes added to the file since the last read, or `None` if it has
    /// been cut short or written again.
    fn added(&self) -> io::Result<Option<Vec<u8>>> {
        let mut file = fs::File::open(&self.path)?;
        let tail = self.tail.len() as u64;
        if file.metadata()?.len() < self.read {
            return Ok(None);
        }
        file.seek(SeekFrom::Start(self.read - tail))?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        if !bytes.starts_with(&self.tail) {
            return Ok(None);
        }
        bytes.drain(..self.tail.len());
        Ok(Some(bytes))
    }
}

/// One line of tracing's newline-delimited JSON, onto `events` if it is an
/// event and onto `errors` if it is not. Blank lines are passed over.
fn parse_line(
    path: &Path,
    number: usize,
    line: &str,
    events: &mut impl Extend<Event>,
    errors: &mut Vec<Error>,
) {
    if line.trim().is_empty() {
        return;
    }
    match parse(line) {
        Ok(event) => events.extend([event]),
        Err(e) => errors.push(Error::Json(path.display().to_string(), number, e)),
    }
}

fn parse(line: &str) -> Result<Event, String> {
    match serde_json::from_str::<Event>(line) {
        Ok(event) if event.is_event_like() => Ok(event),
        Ok(_) => Err("JSON object is not a tracing event".to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

impl Input for FileInput {
    fn refresh(&mut self) -> Result<(), Error> {
        let mut errors = Vec::new();
        let mut events = VecDeque::new();
        let mut appended = true;
        for file in &mut self.files {
            appended &= file.read_more(&mut events, &mut errors);
        }
        if appended {
            self.events.extend(events);
        } else {
            // Every file again, so that the events which follow are the whole
            // of what the files now hold.
            errors.clear();
            self.events.clear();
            self.rewritten = true;
            for file in &mut self.files {
                *file = File {
                    path: std::mem::take(&mut file.path),
                    ..File::default()
                };
                file.read_more(&mut self.events, &mut errors);
            }
        }
        unless_errors((), errors)
    }

    fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    fn rewritten(&mut self) -> bool {
        std::mem::take(&mut self.rewritten)
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::TempDir;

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
    fn the_first_read_holds_on_to_neither_the_events_nor_the_text() {
        // Either would be kept for as long as the file is watched, at the size
        // of the log or more.
        let dir = TempDir::new();
        let a = dir.write("a.log", &LINES.repeat(100));

        let mut events = Vec::new();
        let (input, errors) = FileInput::read_into(vec![a], &mut events);

        assert!(errors.is_empty());
        assert_eq!(events.len(), 200);
        assert_eq!(input.events.capacity(), 0);
        assert!(input.files[0].tail.capacity() <= 2 * TAIL);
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
        assert!(!input.rewritten());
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
        assert!(input.rewritten());
        assert!(!input.rewritten(), "said once");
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
    fn a_file_which_was_never_there_does_not_have_the_others_read_again() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);
        let late = dir.path("late.log");
        let (mut input, _) = FileInput::new_lossy(vec![a.clone(), late.clone()]);
        while input.next_event().is_some() {}

        let three = r#"{"level":"INFO","fields":{"message":"three"}}"#;
        fs::write(&a, format!("{LINES}{three}\n")).unwrap();
        assert_eq!(messages(input.refresh().unwrap_err()).len(), 1);
        assert!(!input.rewritten());
        assert_eq!(input.next_event().unwrap().message(), Some("three"));
        assert!(input.next_event().is_none());

        // And it is read once it is there.
        fs::write(&late, LINES).unwrap();
        input.refresh().unwrap();
        assert!(!input.rewritten());
        assert_eq!(input.events().count(), 2);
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
    fn no_paths_is_an_empty_input() {
        let mut input = FileInput::new(Vec::new()).unwrap();

        assert!(input.paths().is_empty());
        assert!(input.next_event().is_none());
        input.refresh().unwrap();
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
        // The events read before it vanished are gone with it: the input is
        // read again from the start, and it is not there.
        assert!(input.rewritten());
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
        // The good lines in front of it are still there, and still waiting to
        // be handed out.
        assert!(!input.rewritten());
        assert_eq!(input.events().count(), 2);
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
        let (mut input, errors) = FileInput::new_lossy(vec![dir.0.clone()]);

        assert_eq!(errors.len(), 1);
        let message = errors[0].to_string();
        assert!(message.contains(&dir.0.display().to_string()), "{message}");
        assert!(input.next_event().is_none());
    }

    #[test]
    fn the_same_file_twice_is_read_twice() {
        // Nothing deduplicates the paths, so the events arrive twice; this
        // pins that down rather than leaving it to chance.
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let input = FileInput::new(vec![a.clone(), a]).unwrap();
        assert_eq!(input.events().count(), 4);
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
        assert!(!input.rewritten());
    }

    #[test]
    fn a_truncated_file_is_read_again_from_the_start_and_then_as_it_grows() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        while input.next_event().is_some() {}

        // Rotated: one shorter file where two events used to be.
        let after = format!("{}\n", r#"{"level":"INFO","fields":{"message":"after"}}"#);
        fs::write(&a, &after).unwrap();
        input.refresh().unwrap();
        assert!(input.rewritten());
        assert_eq!(input.next_event().unwrap().message(), Some("after"));
        assert!(input.next_event().is_none());

        // As the rotated file fills up again, only what is new comes back.
        let later = r#"{"level":"INFO","fields":{"message":"later"}}"#;
        fs::write(&a, format!("{after}{later}\n")).unwrap();
        input.refresh().unwrap();
        assert!(!input.rewritten());
        assert_eq!(input.next_event().unwrap().message(), Some("later"));
        assert!(input.next_event().is_none());
    }

    #[test]
    fn a_file_written_again_longer_is_read_again_from_the_start() {
        // Longer than what was read, so the size alone would pass it off as
        // added to.
        let dir = TempDir::new();
        let a = dir.write("a.log", LINES);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        while input.next_event().is_some() {}

        let other = r#"{"level":"INFO","fields":{"message":"a different and longer first line"}}"#;
        fs::write(&a, format!("{other}\n{other}\n{other}\n")).unwrap();
        input.refresh().unwrap();
        assert!(input.rewritten());
        assert_eq!(input.events().count(), 3);
    }

    #[test]
    fn a_line_still_being_written_is_read_once_it_is_whole() {
        let dir = TempDir::new();
        let line = r#"{"level":"INFO","fields":{"message":"one"}}"#;
        let a = dir.write("a.log", &line[..10]);

        let (mut input, errors) = FileInput::new_lossy(vec![a.clone()]);
        // Reported, as a reread reports it: a line which is never finished is
        // as much a problem as any other.
        assert_eq!(errors.len(), 1);
        assert!(input.next_event().is_none());

        fs::write(&a, format!("{line}\n")).unwrap();
        input.refresh().unwrap();
        assert!(!input.rewritten(), "only added to");
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
    }

    #[test]
    fn a_line_cut_short_inside_a_character_is_read_once_it_is_whole() {
        // Half a character is not UTF-8, which must not be taken for the file
        // having been written again: that would drop every event in it.
        let dir = TempDir::new();
        let one = format!(
            "{LINES}{}\n",
            r#"{"level":"INFO","fields":{"message":"café"}}"#
        );
        let cut = one.find('é').unwrap() + 1;
        let a = dir.path("a.log");
        fs::write(&a, &one.as_bytes()[..cut]).unwrap();

        let (mut input, errors) = FileInput::new_lossy(vec![a.clone()]);
        assert_eq!(errors.len(), 1);
        assert!(input.next_event().is_some());
        assert!(input.next_event().is_some());
        assert!(input.next_event().is_none());

        fs::write(&a, &one).unwrap();
        input.refresh().unwrap();
        assert!(!input.rewritten(), "only added to");
        assert_eq!(input.next_event().unwrap().message(), Some("café"));
    }

    #[test]
    fn a_line_read_before_its_newline_is_not_counted_twice() {
        // Its newline arrives at the front of the next read, which would
        // otherwise be taken for a line of its own and number every line
        // after it one too many.
        let dir = TempDir::new();
        let line = r#"{"level":"INFO","fields":{"message":"one"}}"#;
        let a = dir.write("a.log", line);

        let mut input = FileInput::new(vec![a.clone()]).unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("one"));

        fs::write(&a, format!("{line}\nnot json\n")).unwrap();
        let errors = messages(input.refresh().unwrap_err());
        assert!(errors[0].contains(":2:"), "{}", errors[0]);
        assert!(!input.rewritten());
    }
}
