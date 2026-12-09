use crate::{
    UserError,
    cmd::{
        CmdState, Command, Shorthand,
        args::ParsedArg,
        cmds::{placeholder_arg, search::term},
        quote,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn highlight() -> Self {
        Command {
            name: "highlight",
            aliases: &[],
            help: "Highlight a search term.

`TERM`: the text to highlight (optionally quoted).

Highlights the term like `search`, but does not filter events.

With no argument, resets the highlighted term.
",
            signature: "highlight [TERM]",
            historic: true,
            state: Some(CmdState {
                // Quoted as `search` quotes its term, and for the same reason.
                show: |state| match &state.highlight {
                    None => "Highlight: none".to_owned(),
                    Some(term) => format!("Highlight: {}", quote(term, '"')),
                },
                reset: |state| state.highlight = None,
            }),
            shorthand: Shorthand::Abbrev,
            exec: highlight,
            complete_arg,
        }
    }
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    placeholder_arg(index, arg, "<TERM?>")
}

fn highlight(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    session.state.highlight = term(&args, "term to highlight")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::cmds::{exec, exec_args};
    use crate::session::Blind;

    /// The highlighted term a line leaves behind.
    fn highlighted(args: &str) -> Option<String> {
        exec_args(&Command::highlight(), args)
            .unwrap_or_else(|e| panic!("`highlight {args}` failed: {e}"))
            .state
            .highlight
    }

    #[test]
    fn highlight_sets_the_term_the_line_names() {
        assert_eq!(highlighted("query"), Some("query".to_owned()));
        assert_eq!(highlighted("'slow query'"), Some("slow query".to_owned()));
    }

    #[test]
    fn highlight_on_its_own_drops_the_term() {
        let mut session = exec_args(&Command::highlight(), "query").unwrap();
        exec(&mut session, &Command::highlight(), "").unwrap();
        assert_eq!(session.state.highlight, None);
    }

    #[test]
    fn a_highlight_and_a_search_are_kept_apart() {
        // One narrows the table and the other only marks it, so setting one
        // must neither drop the other nor become it.
        let mut session = exec_args(&Command::search(), "one").unwrap();
        exec(&mut session, &Command::highlight(), "two").unwrap();
        assert_eq!(session.state.search.as_deref(), Some("one"));
        assert_eq!(session.state.highlight.as_deref(), Some("two"));
    }

    #[test]
    fn several_bare_words_are_an_error_rather_than_a_phrase() {
        let Err(error) = exec_args(&Command::highlight(), "slow query") else {
            panic!("`slow query` is two arguments");
        };
        assert_eq!(
            error.to_string(),
            "Expected a single term to highlight: quote a term with spaces in it"
        );
        assert!(exec_args(&Command::highlight(), "(query)").is_err());
    }

    #[test]
    fn show_and_reset_read_the_highlighted_term() {
        let mut session = exec_args(&Command::highlight(), r#""it's""#).unwrap();
        session.handle_input("show highlight", &Blind::default());
        assert_eq!(session.view_state.status.message(), r#"Highlight: "it's""#);

        session.handle_input("reset highlight", &Blind::default());
        assert_eq!(session.state.highlight, None);
        session.handle_input("show highlight", &Blind::default());
        assert_eq!(session.view_state.status.message(), "Highlight: none");
    }

    #[test]
    fn highlight_is_a_frame_in_the_history() {
        let mut session = crate::cmd::cmds::session();
        session.handle_input("highlight one", &Blind::default());
        assert_eq!(session.history().entry_count(), 1);
        assert_eq!(session.history().frames()[0].user_input, "highlight one");

        session.history_prev(&Blind::default());
        assert_eq!(session.state.highlight, None);
    }

    #[test]
    fn a_highlight_leaves_the_summary_alone() {
        // The summary says what narrows the table, and a highlight does not.
        let session = exec_args(&Command::highlight(), "one").unwrap();
        assert_eq!(session.state.summary(), "Showing all events");
    }
}
