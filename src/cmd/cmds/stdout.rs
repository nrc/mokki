use crate::{
    UserError,
    cmd::{
        Command,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::scroll_page,
    },
    data::model::Model,
    input::{InputSource, Output, Pipe},
    session::{Completion, KeyPress, Session, SidebarController, View},
};

impl Command {
    pub const fn stdout() -> Self {
        Command {
            name: "stdout",
            aliases: &[],
            help: "Show what the command being run has printed which is not an event.

out: show only what it printed to stdout
err: show only what it printed to stderr

With neither, shows both, in the order they were printed. The newest lines are at the bottom, and
are kept in view as they arrive unless the panel has been scrolled away from them. The last 1000
lines are kept, and they are thrown away as the command is run again by `run` or `refresh`.",
            signature: "stdout [out | err]?",
            // Opens a side bar and leaves the state alone, as `help` does.
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: stdout,
            complete_arg,
        }
    }
}

const OUT: &str = "out";
const ERR: &str = "err";

fn stdout(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let pipe = match args.as_slice() {
        [] => None,
        [arg] => Some(pipe(arg)?),
        [_, arg, ..] => return Err(arg.error(format!("Unexpected argument: {arg}"))),
    };

    // Said rather than shown as an empty panel, which would read as a command
    // which has printed nothing.
    let message = match session.input() {
        InputSource::CommandLine(_) => None,
        InputSource::Files(_) => Some("The input is files, which have no output to show"),
        InputSource::None => Some("No command is being run, so there is no output to show"),
    };
    if let Some(message) = message {
        session.view_state.status.set_message(message.to_owned());
        return Ok(());
    }

    show_output(session, pipe, true);
    Ok(())
}

/// Open the side bar showing the output of the command being run: `pipe`, or
/// both for `None`.
///
/// `run` and `refresh` open it too, with both, since a command started is one
/// whose output the user wants to see -- anything it prints which is not an
/// event is otherwise nowhere to be seen. They leave the focus at the prompt,
/// as `help` does: the user asked to run something, not to read its output,
/// and the next line typed would otherwise go to the side bar.
pub(super) fn show_output(session: &mut Session, pipe: Option<Pipe>, takes_focus: bool) {
    let output = session.command_output().clone();
    session.view_state.show_sidebar(Box::new(OutputSidebar {
        output,
        pipe,
        takes_focus,
    }));
}

/// The pipe an argument names.
fn pipe(arg: &ParsedArg) -> Result<Pipe, UserError> {
    match &arg.kind {
        ParsedArgKind::Atom(Atom { text, .. }) if text == OUT => Ok(Pipe::Stdout),
        ParsedArgKind::Atom(Atom { text, .. }) if text == ERR => Ok(Pipe::Stderr),
        _ => Err(arg.error(format!("Expected `{OUT}` or `{ERR}`: found {arg}"))),
    }
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    if index > 0 {
        return Completion::None;
    }
    let arg = match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a)) if !a.quoted => a.text.as_str(),
        None => "",
        _ => return Completion::None,
    };
    [OUT, ERR]
        .into_iter()
        .filter(|w| w.starts_with(arg))
        .map(|w| format!("{w} "))
        .collect::<Vec<_>>()
        .into()
}

/// The side bar `stdout` opens: the output of the command being run, read
/// afresh every time it is drawn.
///
/// Holds the session's [`Output`] rather than a copy of the lines, so that it
/// keeps up as the command prints -- and shows the command started in its
/// place by `run` or `refresh`, which is started into the same one.
struct OutputSidebar {
    output: Output,
    /// The one pipe to show, or `None` for both.
    pipe: Option<Pipe>,
    /// Whether it takes the focus as it opens: when asked for by `stdout`,
    /// and not when opened by the command which started what it shows.
    takes_focus: bool,
}

impl SidebarController for OutputSidebar {
    fn command(&self) -> &'static str {
        "stdout"
    }

    fn title(&self) -> String {
        let name = match self.pipe {
            Some(Pipe::Stdout) => "stdout",
            Some(Pipe::Stderr) => "stderr",
            None => "stdout and stderr",
        };
        match self.output.lock().pid() {
            Some(pid) => format!("{name} ({pid})"),
            None => name.to_owned(),
        }
    }

    fn display(&self) -> String {
        let output = self.output.lock();
        let lines: Vec<&str> = output
            .lines()
            .filter(|(pipe, _)| self.pipe.is_none_or(|p| p == *pipe))
            .map(|(_, line)| line)
            .collect();
        lines.join("\n")
    }

    fn takes_focus(&self) -> bool {
        self.takes_focus
    }

    fn tails(&self) -> bool {
        true
    }

    fn on_press(&mut self, key: KeyPress, _session: &mut Session, view: &dyn View) {
        scroll_page(key, view);
    }
}

#[cfg(test)]
mod tests {
    use std::{
        thread,
        time::{Duration, Instant},
    };

    use super::*;
    use crate::{
        cmd::cmds::{exec, session},
        input::CommandInput,
    };

    /// A session running `line`, as `run` would leave it, once the command has
    /// printed `lines` lines which are not events.
    fn running(line: &str, lines: usize) -> Session {
        let mut session = session();
        let input = CommandInput::with_output(line, session.command_output().clone()).unwrap();
        session.run_command(line.to_owned(), input);
        let deadline = Instant::now() + Duration::from_secs(10);
        while session.command_output().lock().lines().count() < lines {
            assert!(Instant::now() < deadline, "timed out waiting for output");
            thread::sleep(Duration::from_millis(10));
        }
        session
    }

    /// The title and text of the side bar `stdout` with `args` opens.
    fn shown(session: &mut Session, args: &str) -> (String, String) {
        exec(session, &Command::stdout(), args).unwrap();
        let side_bar = session.view_state.side_bar.as_ref().expect("a side bar");
        (side_bar.title(), side_bar.display())
    }

    /// A command which prints to both pipes, in an order which does not
    /// depend on which reader thread gets there first.
    const BOTH: &str = "echo one; sleep 0.2; echo two >&2; sleep 0.2; echo three; sleep 5";

    #[test]
    fn stdout_shows_both_pipes_oldest_first() {
        let mut session = running(BOTH, 3);
        let pid = session.command_output().lock().pid().unwrap();
        assert_eq!(
            shown(&mut session, ""),
            (
                format!("stdout and stderr ({pid})"),
                "one\ntwo\nthree".to_owned()
            )
        );
    }

    #[test]
    fn stdout_shows_one_pipe_when_asked() {
        let mut session = running(BOTH, 3);
        let pid = session.command_output().lock().pid().unwrap();
        assert_eq!(
            shown(&mut session, "out"),
            (format!("stdout ({pid})"), "one\nthree".to_owned())
        );
        assert_eq!(
            shown(&mut session, "err"),
            (format!("stderr ({pid})"), "two".to_owned())
        );
    }

    #[test]
    fn the_side_bar_keeps_up_with_the_command() {
        // It reads the output as it is drawn rather than as it opens, so a
        // line printed after it opened is shown.
        let mut session = running("echo one; sleep 0.3; echo two; sleep 5", 1);
        exec(&mut session, &Command::stdout(), "").unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let side_bar = session.view_state.side_bar.as_ref().unwrap();
        while side_bar.display() != "one\ntwo" {
            assert!(Instant::now() < deadline, "{}", side_bar.display());
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_side_bar_follows_the_command_run_in_place_of_the_last() {
        // `run` and `refresh` start the new command into the output the side
        // bar holds, so it shows the new one's lines, under the new pid.
        let mut session = running("echo old; sleep 5", 1);
        exec(&mut session, &Command::stdout(), "").unwrap();
        let input =
            CommandInput::with_output("echo new; sleep 5", session.command_output().clone())
                .unwrap();
        let pid = input.pid();
        session.run_command("echo new; sleep 5".to_owned(), input);

        let side_bar = session.view_state.side_bar.as_ref().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while side_bar.display() != "new" {
            assert!(Instant::now() < deadline, "{}", side_bar.display());
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(side_bar.title(), format!("stdout and stderr ({pid})"));
    }

    #[test]
    fn stdout_takes_the_focus_and_run_does_not() {
        // Asked for by name, the side bar is there to be scrolled through; run
        // leaves the user at the prompt, where they were typing.
        let mut session = running("true", 0);
        exec(&mut session, &Command::stdout(), "").unwrap();
        assert!(session.view_state.side_bar.as_ref().unwrap().takes_focus());

        exec(&mut session, &Command::run(), "true").unwrap();
        assert!(!session.view_state.side_bar.as_ref().unwrap().takes_focus());
        exec(&mut session, &Command::refresh(), "").unwrap();
        assert!(!session.view_state.side_bar.as_ref().unwrap().takes_focus());
    }

    #[test]
    fn files_have_no_output_to_show() {
        // Said in the status bar rather than shown as an empty panel.
        let mut files = Session::new(InputSource::Files(vec!["a.log".into()]), Model::new(), None);
        exec(&mut files, &Command::stdout(), "").unwrap();
        assert!(files.view_state.side_bar.is_none());
        assert_eq!(
            files.view_state.status.message(),
            "The input is files, which have no output to show"
        );

        let mut session = session();
        exec(&mut session, &Command::stdout(), "out").unwrap();
        assert!(session.view_state.side_bar.is_none());
        assert_eq!(
            session.view_state.status.message(),
            "No command is being run, so there is no output to show"
        );
    }

    #[test]
    fn anything_but_out_or_err_is_an_error() {
        // Checked before the input, so a mistake is told of whatever is read.
        let mut session = session();
        for args in ["both", "'out' err", "(out)"] {
            assert!(
                exec(&mut session, &Command::stdout(), args).is_err(),
                "{args}"
            );
        }
        let e = exec(&mut session, &Command::stdout(), "both").unwrap_err();
        assert_eq!(
            e.message(),
            "Expected `out` or `err`: found atomic argument: `both`"
        );
    }

    #[test]
    fn the_argument_completes_to_out_or_err() {
        let complete = |text: &str| {
            let args = crate::cmd::args::parse_args(text).unwrap();
            complete_arg(&Model::new(), &InputSource::None, 0, args.first())
        };
        assert_eq!(
            complete(""),
            vec!["out ".to_owned(), "err ".to_owned()].into()
        );
        assert_eq!(complete("e"), vec!["err ".to_owned()].into());
    }

    #[test]
    fn stdout_is_not_a_frame_in_the_history() {
        assert!(!Command::stdout().historic());
    }
}
