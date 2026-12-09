use crate::{
    UserError,
    cmd::{
        CmdState, Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{complete_word, placeholder_arg, typed_word},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, ViewMode},
};

impl Command {
    pub const fn search() -> Self {
        fn search(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
            let default = match session.state.view {
                ViewMode::Spans => 1,
                _ => 5,
            };
            let (args, context) = context(&args, default)?;
            session.state.search = term(args, "search term")?;
            session.state.search_context = context;
            Ok(())
        }

        Command {
            name: "search",
            aliases: &[],
            help: "(`) Search all data of all events.

`TERM`: the text to search for (optionally quoted).
`with-context [N]` (or `w [N]`): show N rows before and after each found event (default for N is 5 in events view and 1 in spans view).

Shows any event with the search term in any column (shown or not), and in any of the fields the event carries, whether or not a `field(NAME)` column has been asked for.

With no argument, drops the search term and shows all events.

Backtick (`) is a shorthand for search. The rest of the input is treated as the search term.
",
            signature: "search [TERM [with-context [N]]]",
            historic: true,
            state: Some(CmdState {
                show: |state| match state.search_text() {
                    None => "Search: none".to_owned(),
                    Some(text) => format!("Search: {text}"),
                },
                reset: |state| {
                    state.search = None;
                    state.search_context = 0;
                },
            }),
            shorthand: Shorthand::SingleQuotedArg('`'),
            exec: search,
            complete_arg,
        }
    }
}

/// The words which ask for context around what a search finds, unquoted: a
/// quoted one is a term.
const WITH_CONTEXT: [&str; 2] = ["with-context", "w"];

/// The arguments before a `with-context`, and the context it asks for: none
/// without one, `default` where it gives no number.
///
/// Only after a term: `search w` looks for `w`.
fn context(args: &[ParsedArg], default: usize) -> Result<(&[ParsedArg], usize), UserError> {
    let Some(keyword) = args.get(1) else {
        return Ok((args, 0));
    };
    if !matches!(&keyword.kind, ParsedArgKind::Atom(a) if !a.quoted && WITH_CONTEXT.contains(&a.text.as_str()))
    {
        return Ok((args, 0));
    }
    let context = match &args[2..] {
        [] => default,
        [
            arg @ ParsedArg {
                kind:
                    ParsedArgKind::Atom(Atom {
                        text,
                        quoted: false,
                        ..
                    }),
                ..
            },
        ] => text.parse().map_err(|_| {
            arg.error(format!(
                "Unexpected argument: `{arg}`, expected a number of events"
            ))
        })?,
        [arg] => {
            return Err(arg.error(format!(
                "Unexpected argument: `{arg}`, expected a number of events"
            )));
        }
        [_, extra, ..] => {
            return Err(extra.error(format!(
                "Unexpected argument: `{extra}`, `with-context` takes one number"
            )));
        }
    };
    Ok((&args[..1], context))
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

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    match index {
        // `w` is the same word, so only the whole one is offered.
        1 => complete_word(typed_word(arg), &WITH_CONTEXT[..1]),
        _ => placeholder_arg(index, arg, "<TERM?>"),
    }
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

    /// The search term and the context a line leaves behind.
    fn with_context(args: &str) -> (Option<String>, usize) {
        let state = exec_args(&Command::search(), args)
            .unwrap_or_else(|e| panic!("`search {args}` failed: {e}"))
            .state;
        (state.search, state.search_context)
    }

    #[test]
    fn with_context_takes_a_number_of_events() {
        assert_eq!(
            with_context("db with-context 3"),
            (Some("db".to_owned()), 3)
        );
        assert_eq!(with_context("db w 0"), (Some("db".to_owned()), 0));
        assert_eq!(with_context("db"), (Some("db".to_owned()), 0));
    }

    #[test]
    fn with_context_without_a_number_depends_on_the_view() {
        // A span's table is far shorter than the events view's, so it gets
        // less context.
        assert_eq!(with_context("db w"), (Some("db".to_owned()), 1));
        let mut session = exec_args(&Command::view(), "events").unwrap();
        exec(&mut session, &Command::search(), "db w").unwrap();
        assert_eq!(session.state.search_context, 5);
    }

    #[test]
    fn the_context_keyword_alone_or_quoted_is_a_term() {
        // Without a term before it there is nothing to give context to, and
        // quoting is how the word itself is searched for.
        assert_eq!(with_context("w"), (Some("w".to_owned()), 0));
        assert!(exec_args(&Command::search(), "db 'w' 3").is_err());
    }

    #[test]
    fn a_search_without_context_drops_the_last_one_s() {
        let mut session = exec_args(&Command::search(), "db w 3").unwrap();
        exec(&mut session, &Command::search(), "db").unwrap();
        assert_eq!(session.state.search_context, 0);
    }

    #[test]
    fn the_summary_and_show_say_what_context_a_search_has() {
        let state = exec_args(&Command::search(), "db w 3").unwrap().state;
        assert_eq!(state.summary(), r#"Search: "db", with context 3"#);
        let show = Command::search().state.unwrap().show;
        assert_eq!(show(&state), r#"Search: "db", with context 3"#);
    }

    #[test]
    fn a_context_which_is_not_one_number_is_an_error() {
        for args in ["db w x", "db w -1", "db w '3'", "db w 3 4"] {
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
