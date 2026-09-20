use crate::{
    cmd::{
        Command,
        args::{ParsedArg, ParsedArgKind},
    },
    session::Completion,
};

mod clear;
mod close;
mod columns;
mod dirs;
mod exit;
mod filter;
mod help;
mod highlight;
mod history;
mod open;
mod reset;
mod run;
mod search;
mod show;
mod sort;
mod spans;
mod stdout;
mod target;

#[rustfmt::skip]
pub const COMMANDS: [Command; 18] = [
    Command::help(),
    Command::exit(),

    Command::filter(),
    Command::search(),
    Command::sort(),
    Command::columns(),
    Command::highlight(),
    Command::spans(),
    Command::target(),
    Command::dirs(),

    Command::history(),
    Command::show(),
    Command::reset(),
    Command::clear(),

    Command::open(),
    Command::close(),
    Command::run(),
    Command::stdout(),
];

/// Where the help message puts a blank line: after the command each `true` sits
/// under, to break the list into the groups the commands fall into.
#[rustfmt::skip]
pub const CMD_HELP_BREAKS: [bool; 18] = [
    false, true,
    false, false, false, false, false, false, false, true,
    false, false, false, true,
    false, false, false, false,
];

/// Run a command which is not written yet, and check that it really does
/// nothing: a name which is taken but blows up when it is typed would be worse
/// than no name at all.
///
/// Here rather than in each of their files, since every one of them is checked
/// the same way -- and it goes when the last of them is written.
#[cfg(test)]
fn assert_does_nothing(command: &Command) {
    use crate::{
        data::display::Data,
        input::InputSource,
        session::{State, ViewState},
    };

    let name = command.name;
    let view_state = ViewState::new(&InputSource::None, Data::None, &State::default());
    let (state, view) = (command.exec)(State::default(), view_state, Vec::new()).unwrap();

    // `State` is not `PartialEq` -- a whole session's worth of state is not a
    // value -- so what is checked is each part of it.
    let default = State::default();
    assert_eq!(state.columns, default.columns, "{name}");
    assert_eq!(state.sort, default.sort, "{name}");
    assert_eq!(state.filter, default.filter, "{name}");
    assert_eq!(state.sort_filters, default.sort_filters, "{name}");
    assert_eq!(state.search, default.search, "{name}");
    assert!(view.side_bar.is_none(), "{name}");
    assert!(!view.terminate, "{name}");
}

fn no_args_complete(_index: usize, _arg: Option<&ParsedArg>) -> Completion {
    Completion::None
}

/// Candidates for a group of column names which is still being typed, as both
/// `columns` and `sort` take one.
///
/// A group only reaches here while its `(` is still open, since that is what a
/// half-typed group looks like. The whole group is what gets replaced -- the
/// `(` was typed as part of the argument -- so the names already in it are
/// written back in front of each candidate, with the last of them taken as the
/// word being finished.
///
/// `candidates` is what that word could be finished as, which is where the two
/// commands differ: `sort` reads a `+` or `-` in front of a name and `columns`
/// does not.
///
/// Anything but a plain word in the group is nothing this can complete: a
/// quoted string or a pair names no column, and guessing at one would replace
/// what the user typed with something else.
fn complete_column_group(
    group: &[ParsedArg],
    candidates: impl Fn(&str) -> Vec<String>,
) -> Completion {
    // The last name in the group is the one being finished, unless it is
    // finished already -- `(time ` is a group waiting for a second name, not
    // one with `time` still being typed -- in which case a new name is being
    // started and every name in the group is kept in front of it. `(` with
    // nothing after it at all is the same case with nothing to keep.
    let (typed, done) = match group.split_last() {
        Some((last, rest)) if !last.closed => match &last.kind {
            ParsedArgKind::Atom(a) if !a.quoted => (a.text.as_str(), rest),
            _ => return Completion::None,
        },
        Some(_) => ("", group),
        None => ("", &[][..]),
    };

    let mut prefix = "(".to_owned();
    for arg in done {
        let ParsedArgKind::Atom(name) = &arg.kind else {
            return Completion::None;
        };
        // A quoted name is text rather than a column, as it is for the atom
        // still being typed above.
        if name.quoted {
            return Completion::None;
        }
        prefix.push_str(&name.text);
        prefix.push(' ');
    }

    let mut suggestions: Vec<String> = candidates(typed)
        .into_iter()
        .map(|c| format!("{prefix}{c}"))
        .collect();
    // With nothing half-typed inside it, the group is one which could be
    // finished here rather than carried on, so closing it is as much a way of
    // going on as another name is. It is not offered after a name which is
    // still being typed, since that name would be thrown away.
    if typed.is_empty() {
        suggestions.push(format!("{prefix})"));
    }

    if suggestions.is_empty() {
        Completion::None
    } else {
        Completion::Suggestions(suggestions)
    }
}
