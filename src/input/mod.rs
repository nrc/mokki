use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, data::json::Event};

pub mod command;
pub mod file;
pub mod watch;

pub use command::{CommandInput, Output, Pipe};
pub use file::FileInput;
pub use watch::Watcher;

/// A source of [`Event`]s, such as a file being tailed or a running command.
pub trait Input: Send {
    /// Pick up whatever the source has produced since the last call.
    ///
    /// Returns every problem encountered rather than stopping at the first, so
    /// one bad file or malformed line does not hide the rest.
    fn refresh(&mut self) -> Result<(), Error>;

    /// The next available event, or `None` when the input is exhausted for now.
    fn next_event(&mut self) -> Option<Event>;

    /// Every event the source now holds, those already handed out included,
    /// for an input which can be read again from the start.
    ///
    /// `None` for one whose events are gone once they have been handed out --
    /// a command's output, which arrives down a pipe and is not kept. The
    /// difference is what says whether a source which has changed can be
    /// rebuilt from or only added to.
    fn all_events(&self) -> Option<&[Event]> {
        None
    }

    /// Adapt this input into an [`Iterator`] over its events.
    fn events(self) -> Events<Self>
    where
        Self: Sized,
    {
        Events(self)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct NoInput;

impl Input for NoInput {
    fn refresh(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn next_event(&mut self) -> Option<Event> {
        None
    }
}

/// Which input a session was started on, kept as it was named rather than as
/// it was opened.
///
/// An opened [`Input`] cannot say what it came from, and a session which has
/// had its state restored has no input at all until this opens one again, so
/// the source is what the status bar names and what a reload goes back to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum InputSource {
    #[default]
    None,
    Files(Vec<PathBuf>),
    CommandLine(String),
}

impl InputSource {
    /// Opening happens here, before the TUI starts, because this is the last
    /// point at which a failure can be printed: an error reported once the TUI
    /// holds the terminal would be wiped by the alternate screen.
    ///
    pub fn open(self) -> Result<Box<dyn Input>, Error> {
        match self {
            InputSource::None => Ok(Box::new(NoInput)),
            // todo carry on with `FileInput::new_lossy` and show the problems
            // in the status bar, once the status bar shows anything
            InputSource::Files(paths) => Ok(Box::new(FileInput::new(paths)?)),
            InputSource::CommandLine(l) => Ok(Box::new(CommandInput::new(l)?)),
        }
    }
}

impl fmt::Display for InputSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            InputSource::None => write!(f, "No input"),
            InputSource::Files(paths) => {
                for (i, path) in paths.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{}", path.display())?;
                }
                Ok(())
            }
            InputSource::CommandLine(cmd_line) => f.write_str(cmd_line),
        }
    }
}

impl<I: Input + ?Sized> Input for &mut I {
    fn refresh(&mut self) -> Result<(), Error> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
    }

    fn all_events(&self) -> Option<&[Event]> {
        (**self).all_events()
    }
}

impl<I: Input + ?Sized> Input for Box<I> {
    fn refresh(&mut self) -> Result<(), Error> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
    }

    fn all_events(&self) -> Option<&[Event]> {
        (**self).all_events()
    }
}

/// An [`Input`] viewed as an iterator of [`Event`]s; see [`Input::events`].
///
/// `Iterator` and `IntoIterator` cannot be implemented for every `T: Input`
/// directly, since the orphan rule forbids blanket impls of a foreign trait
/// over an uncovered type parameter. This wrapper is local, so it can carry
/// those impls instead; `IntoIterator` then comes from the standard library's
/// blanket impl for all iterators.
pub struct Events<I>(I);

impl<I: Input> Iterator for Events<I> {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        self.0.next_event()
    }
}

impl<I: fmt::Display> fmt::Display for Events<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// One line of tracing's JSON, so that a file has something to read.
    const LINE: &str = concat!(r#"{"level":"INFO","fields":{"message":"one"}}"#, "\n");

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn input_files_are_named_and_opened() {
        let path = std::env::temp_dir().join(format!("sawmill-source-{}.log", std::process::id()));
        fs::write(&path, LINE).unwrap();

        let source = InputSource::Files(vec![path.clone()]);
        // Naming the input is the source's job rather than the opened input's:
        // the session keeps the source, so that what it was started on can be
        // named again -- and opened again -- after the state is restored.
        assert_eq!(source.to_string(), path.display().to_string());

        let input = source.open();
        // `FileInput` reads everything up front, so the file has done its job
        // by now; removing it before asserting keeps a failure from leaving it
        // behind.
        fs::remove_file(&path).unwrap();

        assert!(input.is_ok(), "a file which is there should open");
    }

    #[test]
    fn several_input_files_are_named_as_one_input() {
        // The name is what the status bar says the session was started on, so
        // it has to hold every file rather than just the first of them.
        let source = InputSource::Files(paths(&["a.log", "b.log"]));
        assert_eq!(source.to_string(), "a.log, b.log");
    }

    #[test]
    fn unreadable_files_are_reported_rather_than_opened() {
        let missing = std::env::temp_dir().join("sawmill-no-such-file.log");
        // `Box<dyn Input>` is not `Debug`, so the error comes out by pattern
        // rather than through `unwrap_err`.
        let Err(error) = InputSource::Files(vec![missing.clone()]).open() else {
            panic!("a file which is not there should not open");
        };

        // Opening gathers every problem before it reports any, so one missing
        // file still arrives as a `Multiple` -- of one.
        let messages = messages(error);
        assert_eq!(messages.len(), 1, "{messages:?}");
        assert!(
            messages[0].contains(&missing.display().to_string()),
            "{}",
            messages[0]
        );
    }

    #[test]
    fn no_input_opens_on_nothing() {
        // Nothing named still has a name, since the status bar shows it.
        let source = InputSource::None;
        assert_eq!(source.to_string(), "No input");
        assert!(source.open().is_ok(), "nothing to read is not a failure");
    }

    #[test]
    fn a_command_line_is_named_and_run() {
        // `true` produces no events, which is enough: the source names the
        // command line it was given, and opening it runs that line.
        let source = InputSource::CommandLine("true".to_owned());
        assert_eq!(source.to_string(), "true");
        assert!(source.open().is_ok(), "`true` should run");
    }

    struct Fake {
        name: &'static str,
        pending: Vec<Event>,
        refreshes: usize,
    }

    impl fmt::Display for Fake {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(f, "{}", self.name)
        }
    }

    impl Input for Fake {
        fn refresh(&mut self) -> Result<(), Error> {
            self.refreshes += 1;
            Ok(())
        }

        fn next_event(&mut self) -> Option<Event> {
            if self.pending.is_empty() {
                None
            } else {
                Some(self.pending.remove(0))
            }
        }
    }

    /// The messages of the problems one refresh reported.
    ///
    /// A refresh gathers every problem before it returns, so it fails with an
    /// [`Error::Multiple`] even when only one thing went wrong -- and `Error`
    /// is not `PartialEq`, so what it says stands in for the error itself.
    fn messages(error: Error) -> Vec<String> {
        let Error::Multiple(errors) = error else {
            panic!("a refresh reports its problems together: {error:?}");
        };
        errors.iter().map(Error::to_string).collect()
    }

    fn fake() -> Fake {
        let first = serde_json::from_str(r#"{"level":"INFO","fields":{"message":"one"}}"#).unwrap();
        let second =
            serde_json::from_str(r#"{"level":"WARN","fields":{"message":"two"}}"#).unwrap();
        Fake {
            name: "fake",
            pending: vec![first, second],
            refreshes: 0,
        }
    }

    #[test]
    fn iterates_via_next_event() {
        let events: Vec<Event> = fake().events().collect();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].message(), Some("one"));
        assert_eq!(events[1].message(), Some("two"));
    }

    /// An input whose every refresh fails, for the error path.
    struct Broken;

    impl fmt::Display for Broken {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("broken")
        }
    }

    impl Input for Broken {
        fn refresh(&mut self) -> Result<(), Error> {
            Err(vec![
                Error::Json("broken".to_owned(), 1, "first".to_owned()),
                Error::Json("broken".to_owned(), 2, "second".to_owned()),
            ]
            .into())
        }

        fn next_event(&mut self) -> Option<Event> {
            None
        }
    }

    #[test]
    fn refresh_errors_pass_through_the_forwarding_impls() {
        // Takes its input by value, so passing a `&mut` or a `Box` to it goes
        // through the forwarding impls rather than calling the inner one.
        fn refresh(mut input: impl Input) -> Error {
            input.refresh().unwrap_err()
        }

        // Every problem is reported, not just the first.
        let expected = ["broken:1: first", "broken:2: second"];
        assert_eq!(messages(Broken.refresh().unwrap_err()), expected);

        let mut borrowed = Broken;
        assert_eq!(messages(refresh(&mut borrowed)), expected);
        assert_eq!(
            messages(refresh(Box::new(Broken) as Box<dyn Input>)),
            expected
        );
    }

    impl<I> Events<I> {
        pub fn into_inner(self) -> I {
            self.0
        }

        pub fn get_ref(&self) -> &I {
            &self.0
        }

        pub fn get_mut(&mut self) -> &mut I {
            &mut self.0
        }
    }

    #[test]
    fn events_gives_the_input_back() {
        let mut events = fake().events();
        assert_eq!(events.get_ref().refreshes, 0);

        events.get_mut().refresh().unwrap();
        assert_eq!(events.get_ref().refreshes, 1);

        // Half-consumed, so the input handed back still has the rest.
        assert_eq!(events.next().unwrap().message(), Some("one"));
        let mut input = events.into_inner();
        assert_eq!(input.refreshes, 1);
        assert_eq!(input.next_event().unwrap().message(), Some("two"));
    }

    #[test]
    fn events_displays_as_its_input() {
        assert_eq!(fake().events().to_string(), "fake");
    }

    #[test]
    fn boxed_dyn_input_forwards_next_event_and_refresh() {
        // `Box<dyn Input>` is how the TUI will hold whichever input it opened,
        // so the whole trait has to work through it.
        let mut input: Box<dyn Input> = Box::new(fake());
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        input.refresh().unwrap();
        assert_eq!(input.next_event().unwrap().message(), Some("two"));
        assert!(input.next_event().is_none());
    }
}
