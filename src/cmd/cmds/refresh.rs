use crate::{
    UserError,
    cmd::{Command, args::ParsedArg, cmds::file_list},
    input::InputSource,
    session::Session,
};

impl Command {
    pub const fn refresh() -> Self {
        Command {
            name: "refresh",
            aliases: &[],
            help: "Read the input files again from disk.

Everything is read from the start, so a file which has been rewritten or cut short shows
what it holds now. Does nothing when the input is a command's output.",
            signature: "refresh",
            // What is read is not something to walk back through, as for
            // `open` and `close`: the frames are shown from whatever the
            // session is reading now.
            historic: false,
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

    // A command's output is gone once it has been read, so there is nothing
    // to read again.
    let InputSource::Files(files) = session.input() else {
        return Ok(());
    };
    let files = files.clone();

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
    fn refresh_of_a_command_line_does_nothing() {
        let mut session = Session::new(
            InputSource::CommandLine("cargo run".to_owned()),
            Model::new(),
            None,
        );
        session
            .model
            .extend([serde_json::from_str::<crate::data::json::Event>(LINE).unwrap()]);
        let message = session.view_state.status.message();

        exec(&mut session, &Command::refresh(), "").unwrap();
        // The events already read are kept: there is no reading them again,
        // so a model built from scratch would be an empty one.
        assert_eq!(session.model.event_count(), 1);
        assert_eq!(
            session.input(),
            &InputSource::CommandLine("cargo run".to_owned())
        );
        assert_eq!(session.view_state.status.message(), message);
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
