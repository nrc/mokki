use std::fmt;

use crate::{Error, json::Event};

pub mod command;
pub mod file;

pub use command::CommandInput;
pub use file::FileInput;

/// A source of [`Event`]s, such as a file being tailed or a running command.
///
/// The [`Display`](fmt::Display) supertrait names the input, for use in error
/// messages and in the UI.
pub trait Input: fmt::Display {
    /// Pick up whatever the source has produced since the last call.
    ///
    /// Returns every problem encountered rather than stopping at the first, so
    /// one bad file or malformed line does not hide the rest.
    fn refresh(&mut self) -> Result<(), Error>;

    /// The next available event, or `None` when the input is exhausted for now.
    fn next_event(&mut self) -> Option<Event>;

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

impl fmt::Display for NoInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "No input")
    }
}

impl Input for NoInput {
    fn refresh(&mut self) -> Result<(), Error> {
        Ok(())
    }

    fn next_event(&mut self) -> Option<Event> {
        None
    }
}

impl<I: Input + ?Sized> Input for &mut I {
    fn refresh(&mut self) -> Result<(), Error> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
    }
}

impl<I: Input + ?Sized> Input for Box<I> {
    fn refresh(&mut self) -> Result<(), Error> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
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
    use super::*;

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

    #[test]
    fn into_iterator_comes_from_iterator() {
        // `for` loops go through `IntoIterator`, which std supplies for all
        // iterators, so `Events` gets it without a second impl.
        let mut count = 0;
        for _event in fake().events() {
            count += 1;
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn borrowed_input_is_an_input() {
        let mut input = fake();
        let first: Vec<Event> = (&mut input).events().take(1).collect();
        assert_eq!(first.len(), 1);
        // The original is still usable, with the remaining event.
        assert_eq!(input.next_event().unwrap().message(), Some("two"));
        assert!(input.next_event().is_none());
    }

    #[test]
    fn boxed_dyn_input_is_an_input() {
        let mut input: Box<dyn Input> = Box::new(fake());
        input.refresh().unwrap();
        assert_eq!(input.to_string(), "fake");
        assert_eq!(input.events().count(), 2);
    }

    #[test]
    fn refresh_is_recorded() {
        let mut input = fake();
        input.refresh().unwrap();
        input.refresh().unwrap();
        assert_eq!(input.refreshes, 2);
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
    fn an_exhausted_input_iterates_as_empty() {
        let mut input = fake();
        while input.next_event().is_some() {}
        assert_eq!(input.events().count(), 0);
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
