use std::fmt;

use crate::json::Event;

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
    fn refresh(&mut self) -> Result<(), Vec<String>>;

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

impl<I: Input + ?Sized> Input for &mut I {
    fn refresh(&mut self) -> Result<(), Vec<String>> {
        (**self).refresh()
    }

    fn next_event(&mut self) -> Option<Event> {
        (**self).next_event()
    }
}

impl<I: Input + ?Sized> Input for Box<I> {
    fn refresh(&mut self) -> Result<(), Vec<String>> {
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
        fn refresh(&mut self) -> Result<(), Vec<String>> {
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
}
