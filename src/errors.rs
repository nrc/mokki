use std::fmt;

use crate::cmd::args::{ParsedArg, shift_positions};

#[derive(Debug, errare::Error)]
pub enum Error {
    #[display("expected either input files or a command line, but not both")]
    InconsistentOptions,
    #[display("unknown option: `{0}`")]
    UnknownOption(String),
    #[display("{0}")]
    #[from]
    Io(std::io::Error),
    #[display("could not open file {1}: {0}")]
    #[from]
    FileOpen(std::io::Error, String),
    #[display("could not write to file {1}: {0}")]
    FileWrite(std::io::Error, String),
    #[display("multiple errors")]
    #[from]
    Multiple(Vec<Error>),
    #[display("{0}:{1}: {2}")]
    Json(String, usize, String),
    #[display("could not watch files: {0}")]
    #[from]
    Watch(notify::Error),
}

#[derive(Debug, PartialEq, errare::Error)]
pub(crate) enum UserError {
    #[display("{0}")]
    #[from]
    InputError(InputError),
    #[display("{0}")]
    Other(String),
    #[display("{0}")]
    UnclosedParen(InputError, ParsedArg),
}

impl UserError {
    /// What the error says, with the span it points at left off.
    ///
    /// The span is where the message goes on the screen rather than part of
    /// what it says, so anything which reads the message back -- a test,
    /// another error quoting this one -- wants this and not `to_string`.
    pub(crate) fn message(&self) -> &str {
        match self {
            UserError::InputError(e) | UserError::UnclosedParen(e, _) => &e.message,
            UserError::Other(message) => message,
        }
    }

    /// Move the span the error points at along by `offset`.
    ///
    /// An error found while reading part of a line counts from the start of
    /// that part, and the caret is drawn against the whole line, so whoever
    /// cut the part out puts back what it removed -- as [`shift_positions`]
    /// does for the arguments which parsed.
    ///
    /// [`shift_positions`]: crate::cmd::args::shift_positions
    pub(crate) fn shift(self, offset: usize) -> UserError {
        match self {
            UserError::InputError(e) => UserError::InputError(e.shift(offset)),
            // The arguments which did parse are counted from the same place
            // the span is, so they move with it.
            UserError::UnclosedParen(e, arg) => UserError::UnclosedParen(
                e.shift(offset),
                shift_positions(vec![arg], offset)
                    .pop()
                    .expect("one argument in, one argument out"),
            ),
            // Nothing in the line to point at, so nothing to move.
            e @ UserError::Other(_) => e,
        }
    }

    /// Say what could have been typed instead, as [`InputError::suggesting`]
    /// does.
    pub(crate) fn suggesting(self, label: &str, suggestions: Vec<String>) -> UserError {
        match self {
            UserError::InputError(e) => UserError::InputError(e.suggesting(label, suggestions)),
            UserError::UnclosedParen(e, arg) => {
                UserError::UnclosedParen(e.suggesting(label, suggestions), arg)
            }
            UserError::Other(_) => unreachable!(),
        }
    }
}

/// Something wrong with one place in the line the user typed: what is wrong,
/// and the span to point at it with.
///
/// Positions and lengths are counted in characters rather than bytes, so that
/// they line up with the columns the line is drawn in.
#[derive(Debug, PartialEq)]
pub(crate) struct InputError {
    pub(crate) message: String,
    /// `u32` rather than `usize` to keep the error small: it is the `Err` of
    /// most of the `Result`s in the crate, and a line too long to count in one
    /// is a line nobody typed. See [`narrow`] for what happens to one anyway.
    position: u32,
    len: u32,
    /// A label for the suggestions, followed by the suggestions themselves.
    ///
    /// The label is the first element rather than a field of its own so that
    /// the whole of this is one allocation: an error carries this everywhere
    /// it goes, and most errors have nothing to suggest.
    ///
    /// Empty means there is nothing to suggest and no line to draw. A label
    /// alone is not the same thing: it says the list under it is empty, which
    /// is an answer, and is drawn.
    pub(crate) suggestions: Vec<String>,
}

impl InputError {
    /// An error about the `len` characters at `position`.
    pub(crate) fn new(position: usize, len: usize, message: String) -> InputError {
        InputError {
            message,
            position: narrow(position),
            len: narrow(len),
            suggestions: Vec::new(),
        }
    }

    /// The same, with what could have been typed there instead. `label` says
    /// how to read the list -- "expected one of", "could be any of" -- since
    /// it is not always a list of what would have been accepted.
    pub(crate) fn with_suggestions(
        position: usize,
        len: usize,
        message: String,
        label: &str,
        suggestions: Vec<String>,
    ) -> InputError {
        InputError::new(position, len, message).suggesting(label, suggestions)
    }

    /// Add suggestions to an error built without them, for the caller which
    /// has the span from somewhere else -- the argument the error is about.
    pub(crate) fn suggesting(mut self, label: &str, suggestions: Vec<String>) -> InputError {
        self.suggestions = [label.to_owned()].into_iter().chain(suggestions).collect();
        self
    }

    /// The suggestions written as one line, or `None` when there are none.
    ///
    /// A label with an empty list is still worth showing -- it says the list
    /// is empty, which is an answer -- so it is shown on its own.
    pub(crate) fn suggestion_line(&self) -> Option<String> {
        let (label, suggestions) = self.suggestions.split_first()?;
        // The bullet either way: it is what sets the line apart from the
        // message above it, and a label with nothing under it is as much a
        // line of its own as a full list is.
        if suggestions.is_empty() {
            Some(format!("- {label}"))
        } else {
            Some(format!("- {label}: {}", suggestions.join(", ")))
        }
    }

    /// What is wrong at the span, without the span itself; see
    /// [`UserError::message`].
    pub(crate) fn message(&self) -> &str {
        &self.message
    }

    /// Where the caret goes, as `(position, length)`.
    ///
    /// Counted back out to `usize`, which is what the line is indexed and
    /// sliced by; the narrower fields are how the error is stored, not how it
    /// is read.
    pub(crate) fn span(&self) -> (usize, usize) {
        (self.position as usize, self.len as usize)
    }

    /// Move the span along by `offset`; see [`UserError::shift`].
    pub(crate) fn shift(mut self, offset: usize) -> InputError {
        self.position = self.position.saturating_add(narrow(offset));
        self
    }
}

/// A position or a length as the error stores it.
///
/// Saturating rather than wrapping: a line which overflows this has no caret
/// worth drawing anyway, and the last column is a better wrong answer than the
/// first one.
fn narrow(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Only the span and the message: the suggestions are a line of their own
/// wherever there is room to draw one, and this is the one-line form.
impl fmt::Display for InputError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{},{}: {}", self.position, self.len, self.message)
    }
}

/// `Ok(value)`, unless problems were collected on the way to it.
///
/// Every path which can fail here gathers all of its problems rather than
/// stopping at the first, so every one of them ends this way.
pub(crate) fn unless_errors<T>(value: T, errors: Vec<Error>) -> Result<T, Error> {
    if errors.is_empty() {
        Ok(value)
    } else {
        Err(errors.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_with_no_suggestions_has_no_line_of_them() {
        // The line is only drawn when there is one, so an error built without
        // suggestions must not turn into one with an empty list.
        let error = InputError::new(2, 3, "no good".to_owned());
        assert_eq!(error.suggestion_line(), None);
        assert_eq!(error.span(), (2, 3));
        assert_eq!(error.to_string(), "2,3: no good");
    }

    #[test]
    fn suggestions_are_listed_after_their_label() {
        let error = InputError::with_suggestions(
            0,
            1,
            "no good".to_owned(),
            "expected one of",
            vec!["a".to_owned(), "b".to_owned()],
        );
        assert_eq!(
            error.suggestion_line(),
            Some("- expected one of: a, b".to_owned())
        );
        // The list is a line of its own, so it stays out of what the error
        // says and out of the way of a test which reads that back.
        assert_eq!(error.message(), "no good");
        assert_eq!(error.to_string(), "0,1: no good");
    }

    #[test]
    fn a_label_with_nothing_under_it_is_still_shown() {
        // An empty list is an answer -- there is nothing to suggest -- and
        // "expected one of: " with nothing after it would read as a bug.
        let error = InputError::with_suggestions(0, 1, "no good".to_owned(), "none left", vec![]);
        assert_eq!(error.suggestion_line(), Some("- none left".to_owned()));
    }

    #[test]
    fn shifting_an_error_moves_the_span_and_leaves_the_rest() {
        let error = UserError::from(InputError::with_suggestions(
            1,
            2,
            "no good".to_owned(),
            "try",
            vec!["a".to_owned()],
        ))
        .shift(4);
        let UserError::InputError(error) = error else {
            panic!("an input error stays one");
        };
        assert_eq!(error.span(), (5, 2));
        assert_eq!(error.suggestion_line(), Some("- try: a".to_owned()));
    }

    #[test]
    fn a_result_is_ok_only_when_nothing_was_collected() {
        unless_errors(1, Vec::new()).unwrap();

        let bad = vec![Error::InconsistentOptions];
        unless_errors(1, bad).unwrap_err();
    }
}
