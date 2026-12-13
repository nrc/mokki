use crate::{
    UserError,
    cmd::{
        CmdState, Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{by_prefix, column_tree, complete_word, navigate::SPANS, typed_word},
        predicate::Predicate,
    },
    data::{filter::span_path, model::Model},
    input::InputSource,
    session::{Completion, Session, ViewMode},
};

impl Command {
    pub const fn view() -> Self {
        Command {
            name: "view",
            aliases: &[],
            help: "Change the view mode.

`MODE`: `events` or `spans`.
`PATH`: only available in `spans` mode. The path to a span used as the root of the span tree. E.g., `outer |> inner.1`. See `navigate spans` for finding id paths to spans. Adds `span >>> PATH` to the current filter (replacing any existing `span >>> ...`).
`histogram` or `hg`: show counts by value for each column, instead of events.
",
            signature: "view [MODE] [PATH] [histogram]",
            historic: true,
            state: Some(CmdState {
                show: |state| {
                    let mode = match &state.view {
                        ViewMode::Grouped(_) => &ViewMode::Events,
                        v => v,
                    };
                    match state.histogram {
                        true => format!("View: {mode}, histogram"),
                        false => format!("View: {mode}"),
                    }
                },
                reset: |state| {
                    state.set_view(ViewMode::default());
                    state.histogram = false;
                },
            }),
            shorthand: Shorthand::Abbrev,
            exec: view,
            complete_arg,
        }
    }
}

/// The words which ask for a histogram, unquoted: a quoted one is a span's
/// path.
const HISTOGRAM: [&str; 2] = ["histogram", "hg"];

fn view(session: &mut Session, mut args: Vec<ParsedArg>) -> Result<(), UserError> {
    let histogram = args.last().is_some_and(|arg| {
        matches!(&arg.kind, ParsedArgKind::Atom(a) if !a.quoted && HISTOGRAM.contains(&a.text.as_str()))
    });
    if histogram {
        args.pop();
    }
    let (mode, path) = match &args[..] {
        [] if histogram => (session.state.view.clone(), None),
        // Unlike `group`, there is no mode for no argument to go back to: the
        // default is one of the two, and `reset view` is the way to it.
        [] => return Err(UserError::Other(expected())),
        [arg] => (parse_mode(arg)?, None),
        [arg, path] => match parse_mode(arg)? {
            ViewMode::Spans => (ViewMode::Spans, Some(parse_path(path)?)),
            _ => {
                return Err(path.error(format!(
                    "Unexpected argument: `{path}`, only `view spans` takes a path"
                )));
            }
        },
        [_, _, extra, ..] => {
            return Err(extra.error(format!(
                "Unexpected argument: `{extra}`, `view` takes a mode and a path at most"
            )));
        }
    };
    session.state.set_view(mode);
    session.state.histogram = histogram;
    if let Some(path) = path {
        session.state.filter =
            Predicate::with_span_window(session.state.filter.take(), Some(&span_path(&path)));
    }

    Ok(())
}

/// A span's path, as one word: quoted, since the `|>` between its levels is
/// spaced, or a root's name on its own.
fn parse_path(arg: &ParsedArg) -> Result<String, UserError> {
    match &arg.kind {
        ParsedArgKind::Atom(Atom { text, .. }) => Ok(text.clone()),
        _ => Err(arg.error(format!(
            "Unexpected argument: `{arg}`; expected the path of a span, as `'outer |> inner'`"
        ))),
    }
}

/// The mode an argument names, by a prefix: `s` is `spans`.
fn parse_mode(arg: &ParsedArg) -> Result<ViewMode, UserError> {
    let ParsedArgKind::Atom(Atom { text, .. }) = &arg.kind else {
        return Err(arg.error(format!("Unexpected argument: `{arg}`; {}", expected())));
    };
    let modes: Vec<(String, ViewMode)> = ViewMode::SWITCHABLE
        .iter()
        .map(|m| (m.to_string(), m.clone()))
        .collect();
    by_prefix(arg, text, &modes, "`events` or `spans`")
}

/// What `view` takes, for the errors which say it did not get it.
fn expected() -> String {
    let modes: Vec<String> = ViewMode::SWITCHABLE
        .iter()
        .map(|m| format!("`{m}`"))
        .collect();
    format!("Expected one of {}", modes.join(" or "))
}

fn complete_arg(
    model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    _index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let typed = typed_word(arg);
    // `hg` is the same word as `histogram`, so it is offered only once the
    // typed word has gone past what `histogram` starts with.
    let histogram = HISTOGRAM
        .into_iter()
        .filter(|w| typed.is_some_and(|t| w.starts_with(t)))
        .take(1);
    let is_histogram = |a: &ParsedArg| a.unquoted().is_some_and(|t| HISTOGRAM.contains(&t));
    match before {
        // Nothing comes after `histogram`.
        _ if before.iter().any(is_histogram) => Completion::None,
        [] => complete_word(
            typed,
            ViewMode::SWITCHABLE
                .iter()
                .map(|m| m.to_string())
                .chain(histogram.map(str::to_owned)),
        ),
        [mode] if matches!(parse_mode(mode), Ok(ViewMode::Spans)) => {
            let paths = match column_tree::complete(model, &SPANS, 0, arg) {
                Completion::Suggestions(paths) => paths,
                _ => Vec::new(),
            };
            let histogram = match complete_word(typed, histogram) {
                Completion::Suggestions(words) => words,
                _ => Vec::new(),
            };
            paths
                .into_iter()
                .chain(histogram)
                .collect::<Vec<_>>()
                .into()
        }
        [_] | [_, _] => complete_word(typed, histogram),
        _ => Completion::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::{
            Column,
            cmds::{exec, exec_args},
        },
        session::Blind,
    };

    #[test]
    fn switching_between_events_and_spans_drops_the_search_context() {
        // Context is counted in rows of the view's tables, so what suits the
        // events view is far too much for a span's. Grouping, in and out, is
        // the events view throughout.
        let mut session = exec_args(&Command::view(), "events").unwrap();
        exec(&mut session, &Command::search(), "x w 3").unwrap();
        exec(&mut session, &Command::view(), "events").unwrap();
        exec(&mut session, &Command::group(), "level").unwrap();
        exec(&mut session, &Command::view(), "events").unwrap();
        exec(&mut session, &Command::group(), "level").unwrap();
        exec(&mut session, &Command::group(), "").unwrap();
        assert_eq!(session.state.search_context, 3);

        exec(&mut session, &Command::view(), "spans").unwrap();
        assert_eq!(session.state.search_context, 0);

        // `group` and `reset view` switch between the two as well.
        exec(&mut session, &Command::search(), "x w 3").unwrap();
        exec(&mut session, &Command::group(), "level").unwrap();
        assert_eq!(session.state.search_context, 0);
        exec(&mut session, &Command::search(), "x w 3").unwrap();
        session.handle_input("reset view", &Blind::default());
        assert_eq!(session.state.view, ViewMode::Spans);
        assert_eq!(session.state.search_context, 0);
    }

    #[test]
    fn view_sets_the_mode_the_line_names() {
        let mut session = exec_args(&Command::view(), "spans").unwrap();
        assert_eq!(session.state.view, ViewMode::Spans);
        exec(&mut session, &Command::view(), "events").unwrap();
        assert_eq!(session.state.view, ViewMode::Events);
    }

    #[test]
    fn a_mode_is_named_by_a_prefix() {
        assert_eq!(
            exec_args(&Command::view(), "s").unwrap().state.view,
            ViewMode::Spans
        );
        assert_eq!(
            exec_args(&Command::view(), "ev").unwrap().state.view,
            ViewMode::Events
        );
    }

    #[test]
    fn view_on_its_own_is_an_error() {
        // Not a way back to the default, the way it is for `group` and
        // `search`: there is no mode which is the absence of one.
        let Err(error) = exec_args(&Command::view(), "") else {
            panic!("`view` ran with no mode");
        };
        assert_eq!(error.to_string(), "Expected one of `events` or `spans`");
    }

    #[test]
    fn a_path_moves_the_spans_window_in_the_filter() {
        let mut session = exec_args(&Command::view(), "events").unwrap();
        exec(&mut session, &Command::filter(), "level == info").unwrap();
        exec(&mut session, &Command::view(), "spans 'a|>b'").unwrap();
        assert_eq!(session.state.view, ViewMode::Spans);
        let filter = session.state.filter.as_ref().unwrap();
        assert_eq!(filter.span_window().as_deref(), Some("a.0 |> b.0"));
        assert_eq!(
            filter.to_string(),
            r#"(level == "info") & (span >>> "a.0 |> b.0")"#
        );

        // Moved, not added to: two windows would narrow each other.
        exec(&mut session, &Command::view(), "spans a").unwrap();
        let filter = session.state.filter.as_ref().unwrap();
        assert_eq!(
            filter.to_string(),
            r#"(level == "info") & (span >>> "a.0")"#
        );
    }

    #[test]
    fn only_the_spans_view_takes_a_path() {
        let Err(error) = exec_args(&Command::view(), "events a") else {
            panic!("`view events a` ran");
        };
        assert!(
            error
                .to_string()
                .ends_with("only `view spans` takes a path"),
            "{error}"
        );
    }

    #[test]
    fn anything_but_one_mode_is_an_error() {
        for args in ["threads", "events spans", "(spans)", "spans a b"] {
            assert!(exec_args(&Command::view(), args).is_err(), "`view {args}`");
        }
    }

    #[test]
    fn show_and_reset_read_the_mode() {
        let mut session = exec_args(&Command::view(), "events").unwrap();
        session.handle_input("show view", &Blind::default());
        assert_eq!(session.view_state.status.message(), "View: events");

        session.handle_input("reset view", &Blind::default());
        assert_eq!(session.state.view, ViewMode::Spans);
    }

    #[test]
    fn view_is_a_frame_in_the_history() {
        let mut session = crate::cmd::cmds::session();
        session.handle_input("view events", &Blind::default());
        assert_eq!(session.history().entry_count(), 1);

        session.history_prev(&Blind::default());
        assert_eq!(session.state.view, ViewMode::Spans);
    }

    #[test]
    fn the_mode_is_not_in_the_summary() {
        let session = exec_args(&Command::view(), "spans").unwrap();
        assert_eq!(session.state.summary(), "Showing all events");
    }

    #[test]
    fn completion_offers_the_modes_the_word_begins() {
        let complete = |typed: &str| {
            let args = crate::cmd::args::parse_args(typed).unwrap();
            complete_arg(&Model::new(), &InputSource::None, &[], 0, args.first())
        };
        // `hg` spells the same word, so it is offered only once `histogram`
        // is out of reach.
        assert_eq!(
            complete("").suggestions(),
            ["events ", "spans ", "histogram "]
        );
        assert_eq!(complete("s").suggestions(), ["spans "]);
        assert_eq!(complete("hg").suggestions(), ["hg "]);
    }

    #[test]
    fn a_span_path_is_offered_after_spans_and_histogram_after_any_mode() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"outer"}]}"#,
        ]);
        let complete = |line: &str| {
            let mut args = crate::cmd::args::parse_args(line).unwrap();
            let arg = (!line.ends_with(' '))
                .then(|| args.pop())
                .flatten()
                .map(|a| ParsedArg { closed: false, ..a });
            complete_arg(&model, &InputSource::None, &args, args.len(), arg.as_ref())
        };
        let paths = complete("spans ");
        let paths = paths.suggestions();
        assert_eq!(paths.last().unwrap(), "histogram ");
        assert!(paths.iter().any(|p| p.starts_with("outer")), "{paths:?}");
        assert_eq!(complete("events ").suggestions(), ["histogram "]);
        // After a path, and nothing after `histogram`.
        assert_eq!(complete("spans outer ").suggestions(), ["histogram "]);
        assert_eq!(complete("spans histogram "), Completion::None);
    }

    #[test]
    fn histogram_switches_to_the_mode_with_it_and_keeps_the_mode_without() {
        let mut session = exec_args(&Command::view(), "spans hg").unwrap();
        assert_eq!(session.state.view, ViewMode::Spans);
        assert!(session.state.histogram);

        exec(&mut session, &Command::view(), "events").unwrap();
        assert_eq!(session.state.view, ViewMode::Events);
        assert!(!session.state.histogram);

        // Grouping is no mode `view` names, so this is the only way to a
        // histogram of each group.
        exec(&mut session, &Command::group(), "level").unwrap();
        exec(&mut session, &Command::view(), "histogram").unwrap();
        assert_eq!(session.state.view, ViewMode::Grouped(vec![Column::Level]));
        assert!(session.state.histogram);

        session.handle_input("show view", &Blind::default());
        assert_eq!(
            session.view_state.status.message(),
            "View: events, histogram"
        );
        session.handle_input("reset view", &Blind::default());
        assert!(!session.state.histogram);
    }

    #[test]
    fn histogram_follows_a_path_and_a_quoted_one_is_the_path() {
        let session = exec_args(&Command::view(), "spans a hg").unwrap();
        assert!(session.state.histogram);
        let filter = session.state.filter.as_ref().unwrap();
        assert_eq!(filter.span_window().as_deref(), Some("a.0"));

        // A span can be called `hg`.
        let session = exec_args(&Command::view(), "spans 'hg'").unwrap();
        assert!(!session.state.histogram);
        let filter = session.state.filter.as_ref().unwrap();
        assert_eq!(filter.span_window().as_deref(), Some("hg.0"));
    }
}
