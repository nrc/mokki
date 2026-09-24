use crate::{
    UserError,
    cmd::{
        Command,
        args::ParsedArg,
        cmds::{file_list, stdout::show_output},
    },
    input::{CommandInput, InputSource},
    session::Session,
};

impl Command {
    pub const fn refresh() -> Self {
        Command {
            name: "refresh",
            aliases: &[],
            help: "Re-read all inputs and rebuild all internal data. A command being run is killed and run again,
and the `stdout` side bar opened to show what it prints.",
            signature: "refresh",
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: refresh,
            complete_arg: super::no_args_complete,
        }
    }
}

fn refresh(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    if let Some(arg) = args.first() {
        return Err(arg.error(format!("Unexpected argument: {arg}")));
    }

    let files = match session.input() {
        InputSource::None => return Ok(()),
        // A command's output is gone once it has been read, so it is run
        // again from the start, as `run` would run it.
        InputSource::CommandLine(line) => {
            let line = line.clone();
            // Killed before the new one is started rather than when it is
            // replaced, so the two are never running at once to fight over
            // a port or a file. A line which then cannot be started leaves
            // nothing running, but that is `sh` itself failing to start.
            session.stop_command();
            let input = CommandInput::with_output(line.clone(), session.command_output().clone())
                .map_err(|e| UserError::Other(format!("`{line}` could not be run: {e}")))?;
            // Before the message, as in `run`.
            show_output(session, None, false);
            session
                .view_state
                .status
                .set_message(format!("Restarted `{line}` (pid {})", input.pid()));
            session.run_command(line, input);
            return Ok(());
        }
        InputSource::Files(files) => files.clone(),
    };

    // Switched to the files it is already reading: that is what builds the
    // model again from scratch, and starts the watch over on them -- a file
    // which was replaced rather than written to is a new file to watch.
    session
        .view_state
        .status
        .set_message(format!("Refreshed {}", file_list(&files)));
    session.switch_input(InputSource::Files(files));

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::{TempDir, cmd::cmds::exec, data::model::Model};

    const LINE: &str = r#"{"level":"INFO","fields":{"message":"one"}}"#;

    /// A session reading `files`, refreshed once so that its model is what
    /// they hold now.
    fn reading(files: Vec<std::path::PathBuf>) -> Session {
        let mut session = Session::new(InputSource::Files(files), Model::new(), None);
        exec(&mut session, &Command::refresh(), "").unwrap();
        session
    }

    #[test]
    fn refresh_reads_the_files_again() {
        let dir = TempDir::new();
        let a = dir.write("a.log", LINE);
        let mut session = reading(vec![a.clone()]);
        assert_eq!(session.model.event_count(), 1);

        dir.write("a.log", &format!("{LINE}\n{LINE}\n{LINE}\n"));
        exec(&mut session, &Command::refresh(), "").unwrap();
        assert_eq!(session.model.event_count(), 3);
        assert_eq!(session.input(), &InputSource::Files(vec![a.clone()]));
        assert_eq!(
            session.view_state.status.message(),
            format!("Refreshed {}", a.display())
        );
    }

    #[test]
    fn refresh_drops_events_which_are_no_longer_in_the_files() {
        // The model is built again rather than added to: a file which was cut
        // short has events which are no longer there to show.
        let dir = TempDir::new();
        let a = dir.write("a.log", &format!("{LINE}\n{LINE}\n"));
        let mut session = reading(vec![a]);
        assert_eq!(session.model.event_count(), 2);

        dir.write("a.log", "");
        exec(&mut session, &Command::refresh(), "").unwrap();
        assert_eq!(session.model.event_count(), 0);
    }

    #[test]
    fn refresh_of_a_command_line_runs_it_again() {
        // Each run of the command leaves its pid in `runs`, and then keeps
        // going, as a server would.
        let dir = TempDir::new();
        let runs = dir.path("runs");
        let line = format!("echo $$ >> '{}'; sleep 5", runs.display());

        // The command runs on its own time, so is waited for.
        let pids = || {
            std::fs::read_to_string(&runs)
                .map(|runs| runs.lines().map(str::to_owned).collect::<Vec<_>>())
                .unwrap_or_default()
        };
        let wait_for = |n| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while pids().len() < n && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert_eq!(pids().len(), n);
        };

        let mut session = Session::new(InputSource::None, Model::new(), None);
        exec(&mut session, &Command::run(), &format!("\"{line}\"")).unwrap();
        // Or it could be killed before it had said it ran.
        wait_for(1);

        exec(&mut session, &Command::refresh(), "").unwrap();
        assert_eq!(session.input(), &InputSource::CommandLine(line.clone()));
        wait_for(2);
        // The pid said is the new command's, not the one it replaced.
        let pids = pids();
        assert_ne!(pids[0], pids[1]);
        assert_eq!(
            session.view_state.status.message(),
            format!("Restarted `{line}` (pid {})", pids[1])
        );
    }

    #[test]
    fn refresh_of_a_command_line_shows_both_pipes_of_the_output() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        exec(&mut session, &Command::run(), "true").unwrap();
        exec(&mut session, &Command::stdout(), "out").unwrap();

        exec(&mut session, &Command::refresh(), "").unwrap();
        let side_bar = session.view_state.side_bar.as_ref().expect("a side bar");
        assert_eq!(side_bar.command(), "stdout");
        assert!(
            side_bar.title().starts_with("stdout and stderr"),
            "{}",
            side_bar.title()
        );
        assert!(
            session
                .view_state
                .status
                .message()
                .starts_with("Restarted `true`"),
            "{}",
            session.view_state.status.message()
        );
    }

    #[test]
    fn refresh_of_files_opens_no_side_bar() {
        // Files have no output to show.
        let dir = TempDir::new();
        let session = reading(vec![dir.write("a.log", LINE)]);
        assert!(session.view_state.side_bar.is_none());
    }

    #[test]
    fn refresh_of_a_command_line_throws_away_what_it_printed() {
        // Built again from what the new command prints, as the files are
        // built again from what they hold now.
        let mut session = Session::new(
            InputSource::CommandLine("true".to_owned()),
            Model::new(),
            None,
        );
        session
            .model
            .extend([serde_json::from_str::<crate::data::json::Event>(LINE).unwrap()]);

        exec(&mut session, &Command::refresh(), "").unwrap();
        assert_eq!(session.model.event_count(), 0);
    }

    #[test]
    fn refresh_takes_no_arguments() {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let Err(error) = exec(&mut session, &Command::refresh(), "a.log") else {
            panic!("`refresh` takes nothing");
        };
        assert!(
            error.message().starts_with("Unexpected argument"),
            "{error}"
        );
    }

    #[test]
    fn refresh_is_not_a_frame_in_the_history() {
        assert!(!Command::refresh().historic());
    }
}
