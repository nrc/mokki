use crate::{
    UserError,
    cmd::{
        CmdState, Command,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::placeholder_arg,
        quote,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn search() -> Self {
        fn search(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
            session.state.search = term(&args, "search term")?;
            Ok(())
        }

        Command {
            name: "search",
            aliases: &[],
            help: "(`) Search all data of all events.

TERM: the text to search for (optionally quoted).

Shows any event with the search term in any column (shown or not), and in any
of the fields the event carries, whether or not a `field(NAME)` column has been
asked for.

With no argument, drops the search term and shows all events.

Backtick (`) is a shorthand for search. The rest of the input is treated as the search term.
",
            signature: "search [TERM]?",
            historic: true,
            state: Some(CmdState {
                // Quoted as the summary quotes it, so a term holding a quote
                // or a newline is still one line of text.
                show: |state| match &state.search {
                    None => "Search: none".to_owned(),
                    Some(term) => format!("Search: {}", quote(term, '"')),
                },
                reset: |state| state.search = None,
            }),
            shorthand: crate::cmd::Shorthand::SingleQuotedArg('`'),
            exec: search,
            complete_arg,
        }
    }
}

/// The one term a line names, or none for a line with no argument, which is
/// how `search` and `highlight` are cleared. `what` is the term as an error
/// names it.
pub(super) fn term(args: &[ParsedArg], what: &str) -> Result<Option<String>, UserError> {
    match args {
        [] => Ok(None),
        [
            ParsedArg {
                kind: ParsedArgKind::Atom(Atom { text: term, .. }),
                ..
            },
        ] => Ok(Some(term.clone())),
        [arg] => Err(arg.error(format!("Unexpected argument: `{arg}`, expected a {what}"))),
        _ => Err(UserError::Other(format!(
            "Expected a single {what}: quote a term with spaces in it"
        ))),
    }
}

pub(super) fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    placeholder_arg(index, arg, "<TERM?>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::{exec, exec_args};
    use crate::session::State;

    /// The search term a line leaves behind.
    fn search(args: &str) -> Option<String> {
        exec_args(&Command::search(), args)
            .unwrap_or_else(|e| panic!("`search {args}` failed: {e}"))
            .state
            .search
    }

    #[test]
    fn search_sets_the_term_the_line_names() {
        assert_eq!(search("query"), Some("query".to_owned()));
    }

    #[test]
    fn a_quoted_term_is_searched_for_without_its_quotes() {
        // Quoting is how a term with spaces or punctuation in it is typed at
        // all, so the quotes must not be part of what is looked for.
        assert_eq!(search("'slow query'"), Some("slow query".to_owned()));
        assert_eq!(search("'::db'"), Some("::db".to_owned()));
    }

    #[test]
    fn a_term_which_names_a_column_is_still_only_text() {
        // `filter level` asks about the column; `search level` looks for the
        // word, since there is nothing else a search term could be.
        assert_eq!(search("level"), Some("level".to_owned()));
    }

    #[test]
    fn search_on_its_own_shows_every_event_again() {
        // There is no empty term to search for, so a line with nothing to look
        // for drops the search rather than reporting it.
        let mut session = exec_args(&Command::search(), "query").unwrap();
        exec(&mut session, &Command::search(), "").unwrap();
        let state = session.state;
        assert_eq!(state.search, None);
    }

    #[test]
    fn a_search_replaces_the_one_before_it() {
        let mut session = exec_args(&Command::search(), "query").unwrap();
        exec(&mut session, &Command::search(), "failed").unwrap();
        let state = session.state;
        assert_eq!(state.search, Some("failed".to_owned()));
    }

    #[test]
    fn several_bare_words_are_an_error_rather_than_a_phrase() {
        // Only the quotes make a phrase one argument, and taking the first
        // word of several would search for something the user did not type.
        let Err(error) = exec_args(&Command::search(), "slow query") else {
            panic!("`slow query` is two arguments");
        };
        assert_eq!(
            error.to_string(),
            "Expected a single search term: quote a term with spaces in it"
        );
    }

    #[test]
    fn an_argument_which_is_no_term_is_an_error() {
        // A group or a pair is not text to look for, and `()` is not the way
        // to clear a search -- a line with no argument at all is.
        for args in ["(query)", "()", "n: v"] {
            assert!(
                exec_args(&Command::search(), args).is_err(),
                "`search {args}`"
            );
        }
    }

    #[test]
    fn search_leaves_the_rest_of_the_state_alone() {
        // The filter especially: the two narrow the table together, so setting
        // one must not drop the other.
        let mut session = exec_args(&Command::filter(), "level >= warn").unwrap();
        exec(&mut session, &Command::search(), "query").unwrap();
        let state = session.state;
        assert_eq!(state.search, Some("query".to_owned()));
        assert!(state.filter.is_some());
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
    }
}
