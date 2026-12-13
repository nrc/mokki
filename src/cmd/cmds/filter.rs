use crate::{
    UserError,
    cmd::{
        CmdState, Command, Shorthand,
        args::{ParsedArg, ParsedArgKind, Symbol},
        cmds::{column_candidates, complete_field_call, placeholder_arg},
        predicate::Predicate,
    },
    data::{filter::outliers, model::Model},
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn filter() -> Self {
        fn filter(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
            let state = &mut session.state;
            let clear = match args.as_slice() {
                [] => true,
                [
                    ParsedArg {
                        kind: ParsedArgKind::Group(group),
                        ..
                    },
                ] => group.is_empty(),
                _ => false,
            };

            if clear {
                state.filter = None;
                return Ok(());
            }

            // `&=` or `|=` in front: the rest of the line is joined to the
            // filter already set rather than put in its place. With no filter
            // set there is nothing to join it to, and the rest is the filter.
            if let [first, rest @ ..] = args.as_slice()
                && let Some(Ok(symbol @ (Symbol::AndEq | Symbol::OrEq))) =
                    first.unquoted().map(str::parse::<Symbol>)
            {
                let op = match symbol {
                    Symbol::AndEq => Symbol::And,
                    _ => Symbol::Or,
                };
                let rhs = Predicate::parse(rest, &session.model)?;
                state.filter = Some(match state.filter.clone() {
                    Some(lhs) => lhs.join(op, rhs)?,
                    None => rhs,
                });
            } else {
                state.filter = Some(Predicate::parse(&args, &session.model)?);
            }

            let explained: Vec<String> = state
                .filter
                .iter()
                .flat_map(Predicate::outs)
                .map(|out| {
                    let found = outliers(&session.model, out, &state.equivalences);
                    format!("{out}: {found}")
                })
                .collect();
            if !explained.is_empty() {
                session
                    .view_state
                    .status
                    .set_explained(explained.join(", "));
            }

            Ok(())
        }

        Command {
            name: "filter",
            aliases: &["f"],
            help: concat!(
                "Filter the displayed events.

`PREDICATE`: logical predicate for filtering events. If the predicate evaluates to true, the event is retained.

Using `&=` or `|=` adds the predicate to the filter already set; the default is to replace it. E.g., `filter &= level >= warn` keeps the events the current filter keeps and which are at least warnings.

With no predicate, clears the current filter.

The grammar of predicates is:

```
predicate ::= COL | cmp | `!` predicate
            | predicate `&` predicate
            | predicate `|` predicate
            | out(COL, number?)
cmp       ::= value op value | value `<<` range | range `>>` value
range     ::= literal `..` literal | literal `..=` literal
value     ::= literal | COL
literal   ::= number | string
op        ::= `==` | `!=` | `<` | `>` | `<=` | `>=` | `>>` | `<<` | `>>>` | `>><`
```

Where:

- `COL` is one of:
  - the name of a column,
  - `field(NAME)` - to identify a custom field (`f` or any other prefix can be used instead of `field`),
  - `group(ID)` - any field which is part of a group (`fields by event` lists IDs; also allows prefixes of `group`).
- Any fragment may be wrapped in parentheses for precedence.
- A `string` is a single word or a quoted string.
- `out(COL, n)` computes the outliers of `COL` (which may not be a group), `n` is an optional numeric parameter to the outlier detection algorithm, the meaning of which depends on the type of the column.

## Operators

- `==`, `!=`, `<`, `>`, `<=`, and `>=` have their usual meanings.
- `>>` is the 'contains' operator - true if the rhs is contained within the lhs, works for ranges, spans, and other string-like columns.
- `<<` is 'within', the inverse of 'contains': true if the lhs is contained within the rhs.
- `>>>` is 'starts with' - true if the rhs is a prefix of the lhs. For spans, the rhs must be a whole path, see below.
- `>><` is 'ends with' - true if the rhs is a suffix of the lhs.
- `..` and `..=` define ranges, exclusive or inclusive of the upper limit.

A `COL` as an expression with no operators is true if there is any value in that column for an event.

## Spans

Span ids are their name (or the first eight characters if long enough) and a number, e.g., `foo.3` (span ids are shown by `navigate spans` and `detail`). An id without a number is equivalent to `.0`.

Spans are identified using a path notation, using span ids and `|>` as the separator. E.g., `serve |> request.3`. Comparisons of spans are based on these paths. E.g.,

- `span == 'serve |> request.1'` finds events directly in `request.1` inside `serve.0`.
- `span >>> serve` finds events transitively inside `serve.0`.
- `span >>< request.1` finds events directly in `request.1`, wherever it is in the span tree.
- `span >> request` finds events transitively inside every span whose id contains `request`.

In the spans view, an event is treated as if it has all of its spans' fields (the event's field takes priority if a field is present in both). The effect is that if a span is shown based on its fields, then all of its events are shown. Likewise, if any event is shown, then its span will also be shown.
",
                available_columns!()
            ),
            signature: "filter [[&= | |=] PREDICATE]",
            historic: true,
            state: Some(CmdState {
                show: |state| match &state.filter {
                    None => "Filter: none".to_owned(),
                    Some(filter) => format!("Filter: {filter}"),
                },
                reset: |state| state.filter = None,
            }),
            shorthand: Shorthand::Abbrev,
            exec: filter,
            complete_arg,
        }
    }
}

/// The placeholder in an empty place for the predicate; `&=` or `|=` for a
/// first word started with `&` or `|`; and otherwise a column or a field for
/// the word being typed.
fn complete_arg(
    model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let joined = before
        .first()
        .and_then(ParsedArg::unquoted)
        .is_some_and(|w| matches!(w.parse(), Ok(Symbol::AndEq | Symbol::OrEq)));
    let Some(arg) = arg else {
        return match (index, joined) {
            (0, _) | (1, true) => placeholder_arg(0, None, "<PREDICATE>"),
            _ => Completion::None,
        };
    };
    match &arg.kind {
        ParsedArgKind::Atom(a) if !a.quoted => match a.text.as_str() {
            "&" | "|" if index == 0 => vec![format!("{}= ", a.text)].into(),
            typed => column_candidates(typed)
                .into_iter()
                .filter(|c| !c.starts_with(['+', '-']))
                .collect::<Vec<_>>()
                .into(),
        },
        ParsedArgKind::Call(name, args) => complete_field_call(model, name, args).into(),
        _ => Completion::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;
    use crate::cmd::cmds::{exec, exec_args};
    use crate::session::State;

    /// The filter a line leaves behind.
    fn filter(args: &str) -> Option<Predicate> {
        exec_args(&Command::filter(), args)
            .unwrap_or_else(|e| panic!("`filter {args}` failed: {e}"))
            .state
            .filter
    }

    #[test]
    fn filter_sets_the_predicate_the_line_reads_as() {
        let expected =
            Predicate::parse(&parse_args("level >= warn").unwrap(), &Model::new()).unwrap();
        assert_eq!(filter("level >= warn"), Some(expected));
    }

    #[test]
    fn filter_on_its_own_shows_every_event_again() {
        // There is no empty predicate to set, so a line with nothing to filter
        // by is how to drop the filter -- unlike `columns` and `sort`, which
        // report what they hold.
        let mut session = exec_args(&Command::filter(), "level >= warn").unwrap();
        exec(&mut session, &Command::filter(), "").unwrap();
        let state = session.state;
        assert_eq!(state.filter, None);
    }

    #[test]
    fn empty_parens_say_the_same_as_nothing_at_all() {
        // `sort ()` is how a sort order is cleared, so `filter ()` clears a
        // filter rather than failing to be a predicate.
        let mut session = exec_args(&Command::filter(), "level >= warn").unwrap();
        exec(&mut session, &Command::filter(), "()").unwrap();
        let state = session.state;
        assert_eq!(state.filter, None);

        // Parens with a predicate in them are still that predicate, and parens
        // holding nothing but parens are still no predicate.
        assert_eq!(filter("(level >= warn)"), filter("level >= warn"));
        assert!(exec_args(&Command::filter(), "(())").is_err());
    }

    #[test]
    fn a_filter_replaces_the_one_before_it() {
        let mut session = exec_args(&Command::filter(), "level >= warn").unwrap();
        exec(&mut session, &Command::filter(), "message >> x").unwrap();
        let state = session.state;
        assert_eq!(
            state.filter,
            Some(Predicate::parse(&parse_args("message >> x").unwrap(), &Model::new()).unwrap())
        );
    }

    #[test]
    fn a_line_which_is_no_predicate_leaves_the_filter_alone() {
        // The error is the predicate parser's, passed on as it is.
        let Err(error) = exec_args(&Command::filter(), "level == time == span") else {
            panic!("`level == time == span` compares an answer against a column");
        };
        assert_eq!(
            error.to_string(),
            "`==` compares two columns, and its left side is a predicate"
        );
    }

    /// The filter left by one line and then another.
    fn filter_after(first: &str, second: &str) -> Result<Option<Predicate>, UserError> {
        let mut session = exec_args(&Command::filter(), first).unwrap();
        exec(&mut session, &Command::filter(), second)?;
        Ok(session.state.filter)
    }

    #[test]
    fn and_eq_joins_the_line_to_the_filter_already_set() {
        assert_eq!(
            filter_after("level >= warn", "&= message >> x").unwrap(),
            filter("(level >= warn) & (message >> x)")
        );
        assert_eq!(
            filter_after("level >= warn", "|= message >> x").unwrap(),
            filter("(level >= warn) | (message >> x)")
        );
    }

    #[test]
    fn the_whole_of_the_line_is_joined_as_one_predicate() {
        // What follows `&=` is one operand however it is written, so the `|`
        // in it stays inside it rather than binding to the filter already set
        // -- and the filter already set is one operand too.
        assert_eq!(
            filter_after("level | span", "&= message >> x | target").unwrap(),
            filter("(level | span) & ((message >> x) | target)")
        );
    }

    #[test]
    fn a_chain_of_additions_reads_as_the_chain_would_have() {
        let mut session = exec_args(&Command::filter(), "level").unwrap();
        exec(&mut session, &Command::filter(), "&= span").unwrap();
        exec(&mut session, &Command::filter(), "&= target").unwrap();
        assert_eq!(session.state.filter, filter("level & span & target"));
    }

    #[test]
    fn adding_to_no_filter_sets_one() {
        // There is nothing to join to, and failing would make the first
        // filter of a session the one line which cannot be written this way.
        assert_eq!(filter("&= level >= warn"), filter("level >= warn"));
        assert_eq!(filter("|= level >= warn"), filter("level >= warn"));
    }

    #[test]
    fn an_addition_is_checked_as_the_whole_predicate_would_be() {
        // A string on its own is a filter, of a sort, but not something `&`
        // takes; joining after the fact must not build what could not be
        // typed.
        let Err(error) = filter_after("foo", "&= level") else {
            panic!("`foo & level` joins a string to a predicate");
        };
        assert!(error.to_string().contains("true of every event"), "{error}");
    }

    #[test]
    fn and_eq_with_nothing_after_it_is_an_error() {
        // Not a way to clear the filter, which `filter` on its own already is.
        assert!(filter_after("level", "&=").is_err());
        assert!(filter_after("level", "|= ()").is_err());
    }

    #[test]
    fn and_eq_anywhere_but_the_front_is_an_error() {
        let Err(error) = exec_args(&Command::filter(), "level &= span") else {
            panic!("`&=` is no operator");
        };
        assert!(error.to_string().contains("can only come first"), "{error}");
        assert!(exec_args(&Command::filter(), "(&= span)").is_err());
        assert!(exec_args(&Command::filter(), "&= &= span").is_err());
    }

    #[test]
    fn a_quoted_and_eq_is_a_string_to_filter_by() {
        // Quoted, it is text like any other, not a way to add to the filter.
        let Err(error) = filter_after("level", "'&=' span") else {
            panic!("`'&=' span` is two operands with nothing between them");
        };
        assert!(
            !error.to_string().contains("can only come first"),
            "{error}"
        );
    }

    #[test]
    fn each_out_in_the_filter_is_explained_in_the_status_bar() {
        // Every one in the filter, the part already set as well as the part
        // just added.
        let mut session = exec_args(&Command::filter(), "out(level)").unwrap();
        exec(&mut session, &Command::filter(), "&= out(message, 50)").unwrap();
        assert_eq!(
            session.view_state.status.message(),
            "out(level): no outliers found, out(message, 50): no outliers found"
        );
    }

    #[test]
    fn filter_leaves_the_columns_and_the_sort_order_alone() {
        let state = exec_args(&Command::filter(), "level >= warn")
            .unwrap()
            .state;
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
    }
}
