use crate::{
    UserError,
    cmd::{
        Command,
        args::{ParsedArg, ParsedArgKind},
        cmds::placeholder_arg,
        predicate::Predicate,
    },
    data::model::Model,
    session::{Completion, State, ViewState},
};

impl Command {
    pub const fn filter() -> Self {
        fn filter(
            _model: &Model,
            mut state: State,
            view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), UserError> {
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
            } else {
                state.filter = Some(Predicate::parse(&args)?);
            }

            Ok((state, view))
        }

        Command {
            name: "filter",
            aliases: &[],
            help: "Filter the displayed events.

PREDICATE: logical predicate for filtering events. If the predicate evaluates to true, the event is retained.

The grammar of predicates is:

predicate ::= COL | binop | `!` predicate
            | predicate `&` predicate
            | predicate `|` predicate
binop     ::= literal op literal
literal   ::= number | string | COL
op        ::= `==` | `!=` | `<` | `>` | `<=` | `>=` | `>>`

Where COL is the name of a column -- or `field(NAME)`, which is the field called NAME out of the ones the log line carried, and which any prefix of `field` will do for -- a string is a single word or quoted string, and `>>` is the 'contains' operator. Any fragment may be wrapped in parentheses for precedence.

An atomic COL is true if there is any value in that column for an event.

Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
  - `filename`
  - `line`
  - `thread_name`
  - `thread_id`
  - `location` - `filename:line`
  - `thread` - either `thread_name` or `thread_id`.
  - `field(NAME)` - a custom field called NAME.
",
            signature: "filter [PREDICATE]",
            historic: true,
            shorthand: crate::cmd::Shorthand::default(),
            exec: &filter,
            complete_arg: &complete_arg,
        }
    }
}

// todo completions for predicates
fn complete_arg(_model: &Model, index: usize, arg: Option<&ParsedArg>) -> Completion {
    placeholder_arg(index, arg, "<PREDICATE>")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::args::parse_args;
    use crate::{data::display::Data, input::InputSource};

    /// Run a command with the arguments a typed line would have carried it.
    fn exec_args(command: &Command, args: &str) -> Result<(State, ViewState), UserError> {
        let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
        (command.exec)(
            &Model::new(),
            State::default(),
            view_state,
            parse_args(args).expect("the arguments parse"),
        )
    }

    /// The filter a line leaves behind.
    fn filter(args: &str) -> Option<Predicate> {
        exec_args(&Command::filter(), args)
            .unwrap_or_else(|e| panic!("`filter {args}` failed: {e}"))
            .0
            .filter
    }

    #[test]
    fn filter_sets_the_predicate_the_line_reads_as() {
        let expected = Predicate::parse(&parse_args("level >= warn").unwrap()).unwrap();
        assert_eq!(filter("level >= warn"), Some(expected));
    }

    #[test]
    fn a_filter_needs_no_parentheses_around_the_whole_of_it() {
        // The arguments are the predicate, so the parens are only the ones
        // written inside it.
        assert_eq!(filter("a == b & c == d"), filter("(a == b) & (c == d)"));
    }

    #[test]
    fn filter_on_its_own_shows_every_event_again() {
        // There is no empty predicate to set, so a line with nothing to filter
        // by is how to drop the filter -- unlike `columns` and `sort`, which
        // report what they hold.
        let (state, view) = exec_args(&Command::filter(), "level >= warn").unwrap();
        let (state, _) = (Command::filter().exec)(&Model::new(), state, view, Vec::new()).unwrap();
        assert_eq!(state.filter, None);
    }

    #[test]
    fn empty_parens_say_the_same_as_nothing_at_all() {
        // `sort ()` is how a sort order is cleared, so `filter ()` clears a
        // filter rather than failing to be a predicate.
        let (state, view) = exec_args(&Command::filter(), "level >= warn").unwrap();
        let (state, _) =
            (Command::filter().exec)(&Model::new(), state, view, parse_args("()").unwrap())
                .unwrap();
        assert_eq!(state.filter, None);

        // Parens with a predicate in them are still that predicate, and parens
        // holding nothing but parens are still no predicate.
        assert_eq!(filter("(level >= warn)"), filter("level >= warn"));
        assert!(exec_args(&Command::filter(), "(())").is_err());
    }

    #[test]
    fn a_filter_replaces_the_one_before_it() {
        let (state, view) = exec_args(&Command::filter(), "level >= warn").unwrap();
        let args = parse_args("message >> x").unwrap();
        let (state, _) = (Command::filter().exec)(&Model::new(), state, view, args).unwrap();
        assert_eq!(
            state.filter,
            Some(Predicate::parse(&parse_args("message >> x").unwrap()).unwrap())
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

    #[test]
    fn filter_leaves_the_columns_and_the_sort_order_alone() {
        let (state, _) = exec_args(&Command::filter(), "level >= warn").unwrap();
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
    }
}
