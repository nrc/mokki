use crate::{
    UserError,
    cmd::{
        CmdState, Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{by_prefix, complete_word, typed_word},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session, Squash},
};

impl Command {
    pub const fn squash() -> Self {
        Command {
            name: "squash",
            aliases: &[],
            help: "Coallesce similar adjacent rows.

`spans` or `events`: squash only spans or events. Both by default.

For a squashed event or span, `[n]` indicates the number of squashed rows, `...` indicates values which are different for each row and can't be expressed as a range.

Use `reset squash` to turn off squashing.
",
            signature: "squash [spans | events]",
            historic: true,
            state: Some(CmdState {
                show: |state| match state.squash {
                    Squash {
                        events: true,
                        spans: true,
                        ..
                    } => "Squash: events and spans".to_owned(),
                    Squash { events: true, .. } => "Squash: events".to_owned(),
                    Squash { spans: true, .. } => "Squash: spans".to_owned(),
                    _ => "Squash: off".to_owned(),
                },
                reset: |state| state.squash = Squash::default(),
            }),
            shorthand: Shorthand::Abbrev,
            exec: squash,
            complete_arg,
        }
    }
}

const KINDS: [(&str, Squash); 2] = [
    (
        "spans",
        Squash {
            events: false,
            spans: true,
            unsquashed: Vec::new(),
        },
    ),
    (
        "events",
        Squash {
            events: true,
            spans: false,
            unsquashed: Vec::new(),
        },
    ),
];

fn squash(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    session.state.squash = match &args[..] {
        [] => Squash {
            events: true,
            spans: true,
            unsquashed: Vec::new(),
        },
        [arg] => {
            let ParsedArgKind::Atom(Atom { text, .. }) = &arg.kind else {
                return Err(arg.error(format!(
                    "Unexpected argument: `{arg}`; expected `spans` or `events`"
                )));
            };
            by_prefix(arg, text, &KINDS, "`spans` or `events`")?
        }
        [_, extra, ..] => return Err(extra.error(format!("Unexpected argument: {extra}"))),
    };
    Ok(())
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    match index {
        0 => complete_word(typed_word(arg), KINDS.iter().map(|(w, _)| w)),
        _ => Completion::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cmd::cmds::exec_args, session::Blind};

    fn squashed(args: &str) -> Squash {
        exec_args(&Command::squash(), args).unwrap().state.squash
    }

    #[test]
    fn squash_on_its_own_squashes_both_and_a_prefix_names_one() {
        assert_eq!(
            squashed(""),
            Squash {
                events: true,
                spans: true,
                unsquashed: Vec::new(),
            }
        );
        assert_eq!(squashed("s"), KINDS[0].1);
        assert_eq!(squashed("ev"), KINDS[1].1);
    }

    #[test]
    fn anything_but_one_kind_is_an_error() {
        for args in ["threads", "spans events", "(spans)"] {
            assert!(
                exec_args(&Command::squash(), args).is_err(),
                "`squash {args}`"
            );
        }
    }

    #[test]
    fn show_and_reset_read_the_squash() {
        let mut session = exec_args(&Command::squash(), "spans").unwrap();
        session.handle_input("show squash", &Blind::default());
        assert_eq!(session.view_state.status.message(), "Squash: spans");

        session.handle_input("reset squash", &Blind::default());
        assert_eq!(session.state.squash, Squash::default());
    }
}
