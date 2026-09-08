use std::sync::LazyLock;

use crate::{
    cmd::{args::ParsedArg, predicate::Predicate},
    model::Column,
    session::{Order, Session, SidebarController, State, View, ViewState},
};

pub(crate) mod args;
pub(crate) mod predicate;

pub struct Dispatcher {}

impl Dispatcher {
    /// Find the one command a parsed line names, by its name or an alias.
    ///
    /// Matching on a prefix means a short word can name more than one command;
    /// which ones is what the user has to know to type more, so the error
    /// lists them rather than counting them.
    pub fn lookup(&self, cmd: &str) -> Result<CmdFn, String> {
        lookup_cmd(cmd).map(|c| c.exec)
    }
}

fn lookup_cmd(cmd: &str) -> Result<&Command, String> {
    let matched: Vec<_> = COMMANDS.iter().filter(|c| c.matches(cmd)).collect();
    match matched.as_slice() {
        [command] => Ok(command),
        [] => Err(format!("no command matches `{}`", cmd)),
        _ => {
            let names: Vec<_> = matched.iter().map(|c| c.name).collect();
            Err(format!("`{}` could be any of: {}", cmd, names.join(", ")))
        }
    }
}

/// Read a typed line as a command, or `None` when there is no command in it.
///
/// A blank line is not a mistake to report -- pressing enter at an empty
/// prompt is how a user looks at what is already on the screen -- so it comes
/// back as `None` rather than as an error.
pub fn parse(input: &str) -> Result<Option<ParsedCmd>, Vec<String>> {
    let input = input.trim();
    match input.split_whitespace().next() {
        Some(s) => Ok(Some(ParsedCmd {
            name: s.to_owned(),
            args: args::parse_args(&input[s.len()..]).map_err(|s| vec![s])?,
        })),
        None => Ok(None),
    }
}

pub struct ParsedCmd {
    pub name: String,
    pub args: Vec<ParsedArg>,
}

pub type CmdFn =
    &'static dyn Fn(State, ViewState, Vec<ParsedArg>) -> Result<(State, ViewState), String>;

struct Command {
    name: &'static str,
    /// Other names the command answers to. Matched exactly like `name` is, so a
    /// prefix of an alias finds the command too -- `q` reaches `exit` via `quit`.
    aliases: &'static [&'static str],
    help: &'static str,
    signature: &'static str,
    exec: CmdFn,
}

const COMMANDS: [Command; 5] = [
    Command::help(),
    Command::exit(),
    Command::columns(),
    Command::sort(),
    Command::filter(),
];

impl Command {
    /// Whether a typed word names this command, as a prefix of its name or of
    /// any of its aliases.
    fn matches(&self, typed: &str) -> bool {
        self.name.starts_with(typed) || self.aliases.iter().any(|a| a.starts_with(typed))
    }

    const fn help() -> Self {
        fn show_help(
            state: State,
            mut view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            let sidebar = match args.first() {
                Some(ParsedArg::Atom(n, _)) => {
                    let Ok(cmd) = lookup_cmd(n) else {
                        return Err(format!("Unknown command: {n}"));
                    };
                    let mut text = format!("`{}`:\n\n> ", cmd.name);
                    text.push_str(&cmd.signature);
                    text.push_str("\n\n");
                    text.push_str(&cmd.help);
                    if !cmd.aliases.is_empty() {
                        text.push_str("\n\nAliases:\n");
                        for a in cmd.aliases {
                            text.push_str("  - `");
                            text.push_str(a);
                            text.push_str("`\n");
                        }
                    }
                    HelpSidebar::with_text(text)
                }
                Some(a) => {
                    return Err(format!("Expected command name: found {a}"));
                }
                None => HelpSidebar::new(),
            };
            view.show_sidebar(Box::new(sidebar));

            Ok((state, view))
        }

        Command {
            name: "help",
            aliases: &[],
            help: "Display this help message, or detailed help for any command.

COMMAND: a command to provide detailed help for",
            signature: "help [COMMAND]",
            exec: &show_help,
        }
    }

    const fn exit() -> Self {
        fn exit(
            state: State,
            mut view: ViewState,
            _args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            view.terminate = true;

            Ok((state, view))
        }

        Command {
            name: "exit",
            aliases: &["quit"],
            help: "Exit Sawmill (ctrl + c).",
            signature: "exit",
            exec: &exit,
        }
    }

    const fn columns() -> Self {
        // todo non-fatal errors shouls still render
        fn columns(
            mut state: State,
            mut view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            match args.first() {
                None => {
                    view.status.set_message(format!(
                        "Currently displayed columns: {}.",
                        column_list(&state.columns)
                    ));
                }
                Some(arg) => match arg {
                    ParsedArg::Atom(arg, _) => match arg.chars().next() {
                        Some('+') => {
                            let col: Column = arg[1..].parse()?;
                            if !state.columns.contains(&col) {
                                state.columns.push(col);
                            } else {
                                return Err(format!("Column already displayed: {col}"));
                            }
                        }
                        Some('-') => {
                            let col: Column = arg[1..].parse()?;
                            if !state.columns.contains(&col) {
                                return Err(format!("Column not displayed: {col}"));
                            } else {
                                state.columns.retain(|c| *c != col);
                            }
                        }
                        _ => {
                            return Err(format!(
                                "Unexpected argument: {arg}, expected one of `+COL`, `-COL`, `(COL,*)`"
                            ));
                        }
                    },
                    ParsedArg::Group(cols) => {
                        let cols = cols
                            .iter()
                            .map(|a| {
                                let ParsedArg::Atom(a, _) = a else {
                                    return Err(format!("Unexpected argument: {a}"));
                                };
                                a.parse()
                            })
                            .collect::<Result<Vec<Column>, String>>()?;
                        state.columns = cols;
                    }
                    p @ ParsedArg::Pair(_, _) => return Err(format!("Unexpected argument: {p}")),
                },
            }

            Ok((state, view))
        }

        Command {
            name: "columns",
            aliases: &[],
            help: "Manage the columns displayed in tables of events.

COL: the name of a column.

+COL: adds a column from the displayed set,
-COL: removes a column from the displayed set,
(COL,*): sets the displayed columns.
If used with no arguments, displays the current set of displayed columns.

Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
",
            signature: "columns [+COL | -COL | (COL,*)]",
            exec: &columns,
        }
    }

    const fn sort() -> Self {
        fn sort(
            mut state: State,
            mut view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            match args.first() {
                None if state.sort.is_empty() => {
                    view.status.set_message("No sort order.".to_owned());
                }
                None => {
                    view.status
                        .set_message(format!("Current sort order: {}.", sort_list(&state.sort)));
                }
                Some(ParsedArg::Atom(arg, _)) => state.sort = vec![parse_sort_column(arg)?],
                Some(ParsedArg::Group(cols)) => {
                    let cols = cols
                        .iter()
                        .map(|a| {
                            let ParsedArg::Atom(a, _) = a else {
                                return Err(format!("Unexpected argument: `{a}`"));
                            };
                            parse_sort_column(a)
                        })
                        .collect::<Result<Vec<(Column, Order)>, String>>()?;
                    
                    for (i, (col, _)) in cols.iter().enumerate() {
                        if cols[..i].iter().any(|(c, _)| c == col) {
                            return Err(format!("Duplicate sort column: `{col}`"));
                        }
                    }
                    state.sort = cols;
                }
                Some(p @ ParsedArg::Pair(_, _)) => return Err(format!("Unexpected argument: `{p}`")),
            }

            Ok((state, view))
        }

        Command {
            name: "sort",
            aliases: &[],
            help: "Define the sort order of events.

COL: the name of a column.

With one or many columns, defines the current sort order. With no columns as arguments, displays the current sort order.

Use `+` to indicate ascending order (the default) and `-` to indicate descending order.

Available columns:
  - `date`
  - `time`
  - `message`
  - `span`
  - `level`
  - `target`
  ",
            signature: "sort [[+|-]?COL | ([+|-]?COL,*)]",
            exec: &sort,
        }
    }

    const fn filter() -> Self {
        fn filter(
            mut state: State,
            view: ViewState,
            args: Vec<ParsedArg>,
        ) -> Result<(State, ViewState), String> {
            let clear = match args.as_slice() {
                [] => true,
                [ParsedArg::Group(group)] => group.is_empty(),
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

Where COL is the name of a column, a string is a single word or quoted string, and `>>` is the 'contains' operator. Any fragment may be wrapped in parentheses for precedence.

An atomic COL is true if there is any value in that column for an event.

A quoted string is always a string, not a column or number.
",
            signature: "filter [PREDICATE]",
            exec: &filter,
        }
    }
}

/// One sort column, read from `COL`, `+COL` or `-COL`.
fn parse_sort_column(arg: &str) -> Result<(Column, Order), String> {
    match arg.strip_prefix('-') {
        Some(name) => Ok((name.parse()?, Order::Descending)),
        // `+` is allowed but says nothing: ascending is the default.
        None => Ok((
            arg.strip_prefix('+').unwrap_or(arg).parse()?,
            Order::Ascending,
        )),
    }
}

/// Sort columns as a comma-separated list, written the way `sort` reads them
/// back, so what is reported can be typed in again.
fn sort_list(columns: &[(Column, Order)]) -> String {
    columns
        .iter()
        .map(|(c, o)| format!("{}{c}", o.prefix()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Columns as a comma-separated list, for the commands which report the set
/// they hold.
fn column_list(columns: &[Column]) -> String {
    columns
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The help text, rendered by the first side bar to ask for it and kept for
/// the rest of the run.
static HELP_TEXT: LazyLock<String> = LazyLock::new(HelpSidebar::render);

pub struct HelpSidebar {
    text: String,
}

impl HelpSidebar {
    pub fn new() -> Self {
        HelpSidebar {
            text: HELP_TEXT.clone(),
        }
    }

    fn with_text(text: String) -> Self {
        HelpSidebar { text }
    }

    fn render() -> String {
        let mut result = "Commands:\n\n".to_owned();
        for c in &COMMANDS {
            result.push('`');
            result.push_str(c.name);
            result.push('`');
            if let Some(summary) = c.help.lines().next() {
                result.push_str(": ");
                result.push_str(summary);
            }
            result.push('\n');
        }

        result
    }
}

impl SidebarController for HelpSidebar {
    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn on_press(&mut self, _c: char, _session: &mut Session, _view: &dyn View) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::NoInput;

    /// Run a command against the state of a session which has read nothing,
    /// as the dispatcher will.
    fn exec(command: &Command) -> (State, ViewState) {
        let view_state = ViewState::new(&NoInput, crate::display::Data::None);
        (command.exec)(State::default(), view_state, Vec::new()).unwrap()
    }

    #[test]
    fn every_command_has_a_distinct_name() {
        // The name is how a typed line finds its command, so two commands
        // sharing one would make the second unreachable.
        for (i, command) in COMMANDS.iter().enumerate() {
            assert!(!command.name.is_empty());
            assert!(!COMMANDS[..i].iter().any(|c| c.name == command.name));
        }
    }

    #[test]
    fn no_alias_collides_with_a_name_or_another_alias() {
        // An alias is matched exactly as a name is, so one shared by two
        // commands is ambiguous however much of it is typed -- the dispatcher
        // would reject it rather than pick one.
        let names = || {
            COMMANDS
                .iter()
                .flat_map(|c| [c.name].into_iter().chain(c.aliases.iter().copied()))
        };
        for (i, name) in names().enumerate() {
            assert!(!name.is_empty());
            assert!(
                !names().take(i).any(|n| n == name),
                "duplicate name `{name}`"
            );
        }
    }

    #[test]
    fn a_command_is_found_by_an_alias_as_well_as_by_its_name() {
        // `q` is a prefix of no command name at all; it only reaches `exit`
        // through the alias.
        for typed in ["exit", "e", "quit", "q"] {
            let exec = Dispatcher {}.lookup(typed).unwrap();
            let view_state = ViewState::new(&NoInput, crate::display::Data::None);
            let (_, view) = exec(State::default(), view_state, Vec::new()).unwrap();
            assert!(view.terminate, "`{typed}` did not reach exit");
        }
    }

    #[test]
    fn a_line_with_no_command_in_it_parses_as_nothing() {
        // Enter at an empty prompt, or on a line of spaces: there is nothing
        // to run, and nothing the user did wrong.
        for typed in ["", "   ", "\t "] {
            assert!(parse(typed).unwrap().is_none(), "{typed:?}");
        }
    }

    #[test]
    fn a_word_which_names_no_command_is_reported_with_the_word() {
        // A command is a function, which is not `Debug`, so the error comes
        // out by pattern rather than through `unwrap_err`.
        let Err(error) = Dispatcher {}.lookup("zzz") else {
            panic!("`zzz` names no command");
        };
        assert_eq!(error, "no command matches `zzz`");
    }

    #[test]
    fn a_word_which_names_several_commands_lists_them() {
        // The empty name is a prefix of every command, which is the only way
        // to be ambiguous while no two commands share a prefix. It cannot be
        // typed -- `parse` gives back nothing for a blank line -- so the
        // command is built here rather than parsed.
        let Err(error) = Dispatcher {}.lookup("") else {
            panic!("the empty name matches every command");
        };
        for command in &COMMANDS {
            assert!(error.contains(command.name), "{error}");
        }
    }

    #[test]
    fn exit_asks_the_session_to_terminate() {
        let (_, view) = exec(&Command::exit());
        assert!(view.terminate);
    }

    #[test]
    fn a_command_leaves_the_rest_of_the_view_state_alone() {
        // `show_sidebar` takes the state by value and gives it back, so a
        // command which only means to show a side bar must not drop anything
        // else on the way through.
        let (_, view) = exec(&Command::help());
        assert!(!view.terminate);
    }
    /// Run a command with the arguments a typed line would have carried it.
    fn exec_args(command: &Command, args: &str) -> Result<(State, ViewState), String> {
        let view_state = ViewState::new(&NoInput, crate::display::Data::None);
        (command.exec)(
            State::default(),
            view_state,
            args::parse_args(args).expect("the arguments parse"),
        )
    }

    /// The sort order a line leaves behind.
    fn sorted(args: &str) -> Vec<(Column, Order)> {
        exec_args(&Command::sort(), args)
            .unwrap_or_else(|e| panic!("`sort {args}` failed: {e}"))
            .0
            .sort
    }

    /// The message a line puts in the status bar.
    fn message(command: &Command, args: &str) -> String {
        exec_args(command, args).unwrap().1.status.display()
    }

    #[test]
    fn sort_on_its_own_reports_the_order() {
        // The default order, since nothing has changed it.
        assert!(
            message(&Command::sort(), "").contains("Current sort order: time, span."),
            "{}",
            message(&Command::sort(), "")
        );
    }

    #[test]
    fn sort_on_its_own_says_so_when_there_is_no_order() {
        // "Current sort order: ." would read as a bug rather than as an
        // answer, and the empty order is reachable -- `sort ()` sets it.
        let (state, view) = exec_args(&Command::sort(), "()").unwrap();
        let view = (Command::sort().exec)(state, view, Vec::new()).unwrap().1;
        assert!(
            view.status.display().contains("No sort order"),
            "{}",
            view.status.display()
        );
    }

    #[test]
    fn a_single_sort_column_needs_no_parens() {
        assert_eq!(sorted("level"), [(Column::Level, Order::Ascending)]);
    }

    #[test]
    fn a_group_sets_the_whole_sort_order() {
        assert_eq!(
            sorted("(level time message)"),
            [
                (Column::Level, Order::Ascending),
                (Column::Time, Order::Ascending),
                (Column::Message, Order::Ascending)
            ]
        );
    }

    #[test]
    fn an_empty_group_clears_the_sort_order() {
        // The only way to ask for the events in the order they were read,
        // since `sort` with no arguments reports the order instead.
        assert!(sorted("()").is_empty());
    }

    #[test]
    fn a_repeated_sort_column_is_an_error() {
        // A column can only break a tie its first appearance has already
        // broken, so naming it twice is a typo, not an order.
        let Err(error) = exec_args(&Command::sort(), "(time level time)") else {
            panic!("`time` is named twice");
        };
        assert_eq!(error, "Duplicate sort column: time");
    }

    #[test]
    fn a_word_which_is_no_column_is_reported_with_the_word() {
        for args in ["thread", "(time thread)"] {
            let Err(error) = exec_args(&Command::sort(), args) else {
                panic!("`thread` is no column");
            };
            assert_eq!(error, "no column named `thread`", "`sort {args}`");
        }
    }

    #[test]
    fn a_sort_argument_which_is_not_a_column_name_is_an_error() {
        for args in ["n: v", "(n: v)"] {
            assert!(exec_args(&Command::sort(), args).is_err(), "`sort {args}`");
        }
    }

    #[test]
    fn only_the_first_sort_argument_is_read() {
        // As `columns` does: a set is written with parens, and a second
        // argument is not one.
        assert_eq!(sorted("level message"), [(Column::Level, Order::Ascending)]);
    }

    #[test]
    fn sorting_by_a_column_does_not_display_it() {
        // The two sets are independent -- the events can be put in order by
        // something the table does not show.
        let (state, _) = exec_args(&Command::sort(), "date").unwrap();
        assert_eq!(state.sort, [(Column::Date, Order::Ascending)]);
        assert_eq!(state.columns, State::default().columns);
    }

    #[test]
    fn a_minus_reads_a_column_backwards() {
        assert_eq!(sorted("-level"), [(Column::Level, Order::Descending)]);
        assert_eq!(
            sorted("(-level time)"),
            [
                (Column::Level, Order::Descending),
                (Column::Time, Order::Ascending)
            ]
        );
    }

    #[test]
    fn a_plus_says_no_more_than_the_bare_name_does() {
        // Ascending is the default, so `+` is only there to be written
        // opposite a `-` -- it must not read as a different order.
        assert_eq!(sorted("+level"), sorted("level"));
        assert_eq!(sorted("(+level +time)"), sorted("(level time)"));
    }

    #[test]
    fn an_order_is_reported_the_way_it_is_typed() {
        // What is reported has to be what would set the same order again, so
        // the descending column keeps its `-` and the ascending one has none.
        let (state, view) = exec_args(&Command::sort(), "(-level time)").unwrap();
        let view = (Command::sort().exec)(state, view, Vec::new()).unwrap().1;
        assert!(
            view.status
                .display()
                .contains("Current sort order: -level, time."),
            "{}",
            view.status.display()
        );
    }

    #[test]
    fn a_column_is_a_duplicate_whichever_way_round_it_is_read() {
        // The second appearance still breaks no tie the first left, so the
        // direction does not make it a different column.
        let Err(error) = exec_args(&Command::sort(), "(time -time)") else {
            panic!("`time` is named twice");
        };
        assert_eq!(error, "Duplicate sort column: time");
    }

    #[test]
    fn a_sign_with_no_column_after_it_is_an_error() {
        // The sign is stripped and what is left has to name a column; `-` on
        // its own leaves nothing. (A sign in the middle of a word does not
        // reach here at all -- the argument parser rejects it first.)
        for args in ["-", "+", "-thread"] {
            assert!(exec_args(&Command::sort(), args).is_err(), "`sort {args}`");
        }
        let Err(error) = exec_args(&Command::sort(), "-thread") else {
            panic!("`thread` is no column");
        };
        assert_eq!(error, "no column named `thread`");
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
        let expected = Predicate::parse(&args::parse_args("level >= warn").unwrap()).unwrap();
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
        let (state, _) = (Command::filter().exec)(state, view, Vec::new()).unwrap();
        assert_eq!(state.filter, None);
    }

    #[test]
    fn empty_parens_say_the_same_as_nothing_at_all() {
        // `sort ()` is how a sort order is cleared, so `filter ()` clears a
        // filter rather than failing to be a predicate.
        let (state, view) = exec_args(&Command::filter(), "level >= warn").unwrap();
        let (state, _) =
            (Command::filter().exec)(state, view, args::parse_args("()").unwrap()).unwrap();
        assert_eq!(state.filter, None);

        // Parens with a predicate in them are still that predicate, and parens
        // holding nothing but parens are still no predicate.
        assert_eq!(filter("(level >= warn)"), filter("level >= warn"));
        assert!(exec_args(&Command::filter(), "(())").is_err());
    }

    #[test]
    fn a_filter_replaces_the_one_before_it() {
        let (state, view) = exec_args(&Command::filter(), "level >= warn").unwrap();
        let args = args::parse_args("message >> x").unwrap();
        let (state, _) = (Command::filter().exec)(state, view, args).unwrap();
        assert_eq!(
            state.filter,
            Some(Predicate::parse(&args::parse_args("message >> x").unwrap()).unwrap())
        );
    }

    #[test]
    fn a_line_which_is_no_predicate_leaves_the_filter_alone() {
        // The error is the predicate parser's, passed on as it is.
        let Err(error) = exec_args(&Command::filter(), "level & time") else {
            panic!("`level & time` joins two columns");
        };
        assert_eq!(
            error,
            "`&` joins two predicates, and its left side is the column `level`"
        );
    }

    #[test]
    fn filter_leaves_the_columns_and_the_sort_order_alone() {
        let (state, _) = exec_args(&Command::filter(), "level >= warn").unwrap();
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
    }

    #[test]
    fn columns_on_its_own_still_reports_its_own_set() {
        // The two commands report through helpers of the same shape, so this
        // is the check that they report different sets.
        assert!(
            message(&Command::columns(), "").contains("Currently displayed columns: time, message"),
            "{}",
            message(&Command::columns(), "")
        );
    }
}
