use crate::{
    UserError,
    cmd::{
        CmdState, Command,
        args::{Atom, ParsedArg, ParsedArgKind, Symbol},
        cmds::placeholder_arg,
        predicate::Predicate,
    },
    data::model::Model,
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
            if let [
                ParsedArg {
                    kind:
                        ParsedArgKind::Atom(Atom {
                            text,
                            quoted: false,
                            ..
                        }),
                    ..
                },
                rest @ ..,
            ] = args.as_slice()
                && let Ok(symbol @ (Symbol::AndEq | Symbol::OrEq)) = text.parse::<Symbol>()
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

            Ok(())
        }

        Command {
            name: "filter",
            aliases: &[],
            help: concat!(
                "Filter the displayed events.

PREDICATE: logical predicate for filtering events. If the predicate evaluates to true, the event is retained.

The grammar of predicates is:

predicate ::= COL | binop | `!` predicate
            | predicate `&` predicate
            | predicate `|` predicate
binop     ::= literal op literal | literal `<<` range
literal   ::= number | string | COL
range     ::= value `..` value | value `..=` value
value     ::= number | string
op        ::= `==` | `!=` | `<` | `>` | `<=` | `>=` | `>>` | `>>>` | `>><`

Where COL is the name of a column -- or `field(NAME)`, which is the field called NAME out of the ones the log line carried, and which any prefix of `field` will do for, or `group(ID)`, which is any of the fields of the group of events `fields by event` lists as ID, so `x == group(foo)` is `x == field(a) | x == field(b)` and `group(foo)` alone is `field(a) | field(b)` -- a string is a single word or quoted string, `>>` is the 'contains' operator, `>>>` is 'starts with', and `>><` is 'ends with'. `<<` is 'within': `line << 10..20` is lines 10 to 19, `line << 10..=20` includes line 20 too, and the ends are compared the way `>=` and `<` would compare them, so `level << info..=warn` is infos and warnings. Any fragment may be wrapped in parentheses for precedence.

An atomic COL is true if there is any value in that column for an event.

Starting the predicate with `&=` or `|=` adds it to the filter already set rather than replacing it: `filter &= level >= warn` keeps the events the current filter keeps and which are at least warnings, and `|=` joins the two with `|` the same way.

`span` is compared as the span's path: the names of the spans it is inside and its own, joined by ` |> ` -- `span == 'serve |> request'`. A name on its own is a span inside no other; `span >>< request` finds a span by its name wherever it is, and `span >>> serve` a span and everything inside it.

In the spans view, a field an event does not carry is read from the nearest span it is inside which does, so `field(method)` keeps every event inside a span with a `method`. A filter which uses a field also leaves out the spans it finds nothing in: a span is kept where it passes the filter itself -- read by its path, its time, and its fields and those of the spans it is inside -- or where something inside it does.

",
                available_columns!()
            ),
            signature: "filter [PREDICATE]",
            historic: true,
            state: Some(CmdState {
                show: |state| match &state.filter {
                    None => "Filter: none".to_owned(),
                    Some(filter) => format!("Filter: {filter}"),
                },
                reset: |state| state.filter = None,
            }),
            shorthand: crate::cmd::Shorthand::default(),
            exec: filter,
            complete_arg,
        }
    }
}

// todo completions for predicates
fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    placeholder_arg(index, arg, "<PREDICATE>")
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
    fn filter_leaves_the_columns_and_the_sort_order_alone() {
        let state = exec_args(&Command::filter(), "level >= warn")
            .unwrap()
            .state;
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
    }
}
