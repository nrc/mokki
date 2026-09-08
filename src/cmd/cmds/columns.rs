use crate::{
    cmd::{Command, args::ParsedArg},
    model::Column,
    session::{State, ViewState},
};

impl Command {
    pub const fn columns() -> Self {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cmd::args::parse_args, input::NoInput};

    /// Run a command with the arguments a typed line would have carried it.
    fn exec_args(command: &Command, args: &str) -> Result<(State, ViewState), String> {
        let view_state = ViewState::new(&NoInput, crate::display::Data::None);
        (command.exec)(
            State::default(),
            view_state,
            parse_args(args).expect("the arguments parse"),
        )
    }

    /// The message a line puts in the status bar.
    fn message(command: &Command, args: &str) -> String {
        exec_args(command, args).unwrap().1.status.display()
    }

    #[test]
    fn columns_on_its_own_still_reports_its_own_set() {
        // `sort` reports the columns it holds in the same shape, from a list
        // helper of its own, so this is the check that this command reports
        // the displayed set rather than the sort order.
        assert!(
            message(&Command::columns(), "").contains("Currently displayed columns: time, message"),
            "{}",
            message(&Command::columns(), "")
        );
    }
}
