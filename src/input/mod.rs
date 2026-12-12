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

    /// Whether the source has changed since this was last asked other than
    /// by being added to -- a file written again or cut short -- so that the
    /// events handed out before are no longer all there. The events which
    /// follow are then the whole of the source again, from its start.
    fn rewritten(&mut self) -> bool {
        false
    }

    /// Adapt this input into an [`Iterator`] over its events.
    fn events(self) -> Events<Self>
    where
        Self: Sized,
    {
        Events(self)
    }
}

/// Which input a session was started on, kept as it was named rather than as
/// it was opened.
///
/// An opened [`Input`] cannot say what it came from, so this is what the
/// status bar names, what the session file keeps, and what `refresh` goes back
/// to.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum InputSource {
    #[default]
    None,
    Files(Vec<PathBuf>),
    /// A command line, and the directory to run it in if not the current one.
    CommandLine(String, Option<PathBuf>),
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
            InputSource::CommandLine(cmd_line, None) => f.write_str(cmd_line),
            InputSource::CommandLine(cmd_line, Some(dir)) => {
                write!(f, "{cmd_line} (in {})", dir.display())
            }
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

    fn rewritten(&mut self) -> bool {
        (**self).rewritten()
    }
}

impl<I: Input + ?Sized> Input for Box<I> {
    fn refresh(&mut self) -> Result<(), Error> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
    }

    fn rewritten(&mut self) -> bool {
        (**self).rewritten()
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

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn several_input_files_are_named_as_one_input() {
        // The name is what the status bar says the session was started on, so
        // it has to hold every file rather than just the first of them.
        let source = InputSource::Files(paths(&["a.log", "b.log"]));
        assert_eq!(source.to_string(), "a.log, b.log");
    }

    #[test]
    fn no_input_and_a_command_line_are_named() {
        assert_eq!(InputSource::None.to_string(), "No input");
        let line = |dir| InputSource::CommandLine("true".to_owned(), dir);
        assert_eq!(line(None).to_string(), "true");
        assert_eq!(line(Some("/a".into())).to_string(), "true (in /a)");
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
