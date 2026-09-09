use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use super::Input;
use crate::json::Event;
use crate::{Error, unless_errors};

/// Runs a command and reads events from its output as they arrive.
///
/// The command is passed to `sh -c`, so shell syntax (quoting, pipes,
/// redirection) works. Its stdout and stderr are each read on their own
/// thread; lines that parse as tracing events are queued, and anything else is
/// discarded, since a program's ordinary output is interleaved with its logs.
///
/// [`next_event`](Input::next_event) never blocks. `None` means nothing has
/// arrived *yet*, not that the input is finished -- later calls return events
/// the command has produced in the meantime.
pub struct CommandInput {
    cmd_line: String,
    child: Child,
    /// Lines already read off the pipes but not yet handed out.
    queue: VecDeque<Event>,
    receiver: Receiver<Message>,
}

/// What a reader thread sends back: an event, or a problem reading the pipe.
enum Message {
    Event(Box<Event>),
    Error(Error),
}

impl CommandInput {
    /// Spawns `cmd_line` under `sh -c` and starts reading its output.
    pub fn new(cmd_line: impl Into<String>) -> Result<CommandInput, Error> {
        let cmd_line = cmd_line.into();

        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&cmd_line)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;

        let (sender, receiver) = mpsc::channel();

        // Both pipes feed the same queue; `take` leaves `child` without them,
        // so the reader threads own them for as long as they run.
        let stdout = child.stdout.take().expect("stdout was piped");
        let stderr = child.stderr.take().expect("stderr was piped");
        spawn_reader(stdout, "stdout", sender.clone(), &cmd_line);
        spawn_reader(stderr, "stderr", sender, &cmd_line);

        Ok(CommandInput {
            cmd_line,
            child,
            queue: VecDeque::new(),
            receiver,
        })
    }

    /// Whether the command has finished. Events it already produced may still
    /// be queued.
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Moves everything the reader threads have sent so far into the queue,
    /// without waiting for more.
    fn drain(&mut self) -> Result<(), Error> {
        let mut errors = Vec::new();
        loop {
            match self.receiver.try_recv() {
                Ok(Message::Event(event)) => self.queue.push_back(*event),
                Ok(Message::Error(e)) => errors.push(e),
                // Disconnected means both readers are done; whatever they sent
                // has already been received, so there is nothing left to wait
                // for either way.
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        unless_errors((), errors)
    }
}

/// Reads one pipe line by line, forwarding anything that looks like an event.
fn spawn_reader(
    pipe: impl Read + Send + 'static,
    _name: &str,
    sender: Sender<Message>,
    _cmd: &str,
) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let message = match line {
                Ok(line) => match serde_json::from_str::<Event>(&line) {
                    // Not every line is a log line, so non-events are dropped
                    // rather than reported.
                    Ok(event) if event.is_event_like() => Message::Event(Box::new(event)),
                    _ => continue,
                },
                Err(e) => Message::Error(e.into()),
            };

            // The receiver is gone, so nobody is left to read the rest.
            if sender.send(message).is_err() {
                return;
            }
        }
    });
}

impl Input for CommandInput {
    fn refresh(&mut self) -> Result<(), Error> {
        self.drain()
    }

    fn next_event(&mut self) -> Option<Event> {
        self.drain().ok();
        self.queue.pop_front()
    }
}

impl fmt::Display for CommandInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.cmd_line)
    }
}

impl Drop for CommandInput {
    fn drop(&mut self) {
        // Nothing will read the command's output once this is gone, so stop it
        // and reap it rather than leaving a zombie behind.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    const ONE: &str = r#"{"level":"INFO","fields":{"message":"one"}}"#;
    const TWO: &str = r#"{"level":"WARN","fields":{"message":"two"}}"#;

    /// The messages of the problems one refresh reported.
    ///
    /// A refresh gathers every problem before it returns, so it fails with an
    /// [`Error::Multiple`] even when only one thing went wrong.
    fn messages(error: Error) -> Vec<String> {
        let Error::Multiple(errors) = error else {
            panic!("a refresh reports its problems together: {error:?}");
        };
        errors.iter().map(Error::to_string).collect()
    }

    /// Reader threads run concurrently, so wait for output rather than
    /// assuming it has already landed.
    fn wait_for_event(input: &mut CommandInput) -> Event {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(event) = input.next_event() {
                return event;
            }
            assert!(Instant::now() < deadline, "timed out waiting for an event");
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits for the command to finish and for its output to be drained.
    fn wait_for_exit(input: &mut CommandInput) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !input.has_exited() {
            assert!(Instant::now() < deadline, "command did not exit");
            thread::sleep(Duration::from_millis(10));
        }
        // The threads may still be draining the pipes after the process exits.
        thread::sleep(Duration::from_millis(50));
        input.refresh().unwrap();
    }

    #[test]
    fn reads_events_from_stdout() {
        let mut input = CommandInput::new(format!("printf '%s\\n%s\\n' '{ONE}' '{TWO}'")).unwrap();
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
        assert_eq!(wait_for_event(&mut input).message(), Some("two"));
    }

    #[test]
    fn reads_events_from_stderr() {
        let mut input = CommandInput::new(format!("printf '%s\\n' '{ONE}' >&2")).unwrap();
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
    }

    #[test]
    fn ignores_output_that_is_not_an_event() {
        let mut input = CommandInput::new(format!(
            "printf '%s\\n' 'plain text' '{{\"foo\":1}}' '{ONE}'"
        ))
        .unwrap();
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
        wait_for_exit(&mut input);
        assert!(input.next_event().is_none());
        // A line which is not an event is dropped rather than reported, so the
        // refresh which read the other two lines had nothing to say.
        input.refresh().unwrap();
    }

    #[test]
    fn none_is_not_terminal() {
        // Nothing for the first moment, then an event: `next_event` must
        // return `None` and still produce the event on a later call.
        let mut input = CommandInput::new(format!("sleep 0.3; printf '%s\\n' '{ONE}'")).unwrap();
        assert!(input.next_event().is_none());
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
    }

    #[test]
    fn display_is_the_command_line() {
        let cmd = format!("printf '%s\\n' '{ONE}'");
        let input = CommandInput::new(cmd.clone()).unwrap();
        assert_eq!(input.to_string(), cmd);
    }

    #[test]
    fn shell_syntax_works() {
        // Quoting and pipes only work because the string goes through `sh -c`.
        let mut input = CommandInput::new(format!("printf '%s\\n' '{ONE}' | cat")).unwrap();
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
    }

    #[test]
    fn failing_command_is_not_an_error_by_itself() {
        // `sh` spawns fine and reports the failure on stderr, which is not
        // event output, so there is simply nothing to read.
        let mut input = CommandInput::new("exit 3").unwrap();
        wait_for_exit(&mut input);
        assert!(input.next_event().is_none());
    }

    #[test]
    fn exit_is_reported_after_events_are_queued() {
        let mut input = CommandInput::new(format!("printf '%s\\n' '{ONE}'")).unwrap();
        wait_for_exit(&mut input);
        assert!(input.has_exited());
        // Exiting does not discard what the command already produced.
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
    }

    /// Waits until `refresh` reports a problem, or gives up.
    fn wait_for_error(input: &mut CommandInput) -> Error {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if let Err(error) = input.refresh() {
                return error;
            }
            assert!(Instant::now() < deadline, "timed out waiting for an error");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn unreadable_output_is_reported_and_reading_continues() {
        // Output need not be UTF-8; a line that is not is a read error rather
        // than a line that simply is not an event.
        let mut input =
            CommandInput::new(format!(r"printf 'a\377b\n'; printf '%s\n' '{ONE}'")).unwrap();

        let errors = messages(wait_for_error(&mut input));
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert!(errors[0].contains("UTF-8"), "{}", errors[0]);

        // The event after the bad line still arrives.
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
    }

    #[test]
    fn an_error_is_reported_by_the_one_refresh_which_drains_it() {
        let mut input = CommandInput::new(r"printf 'a\377b\n'").unwrap();

        assert_eq!(messages(wait_for_error(&mut input)).len(), 1);

        // Nothing keeps a record of it, so the refreshes after that one report
        // nothing -- including the one inside `wait_for_exit`, which would
        // panic on an error it was handed a second time.
        wait_for_exit(&mut input);
        input.refresh().unwrap();
    }

    #[test]
    fn a_clean_run_reports_no_errors() {
        let mut input = CommandInput::new(format!("printf '%s\\n' '{ONE}'")).unwrap();
        wait_for_exit(&mut input);
        input.refresh().unwrap();
    }

    #[test]
    fn has_exited_is_false_while_the_command_runs() {
        let mut input = CommandInput::new("sleep 5").unwrap();
        assert!(!input.has_exited());
    }

    #[test]
    fn dropping_stops_a_command_that_would_run_on() {
        // Without the kill in `Drop`, this would wait for `sleep` or leave it
        // running with nobody to read it.
        let start = Instant::now();
        drop(CommandInput::new("sleep 30").unwrap());
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "dropping waited for the command"
        );
    }

    #[test]
    fn output_from_both_pipes_is_merged() {
        let mut input = CommandInput::new(format!(
            "printf '%s\\n' '{ONE}' >&2; printf '%s\\n' '{TWO}'"
        ))
        .unwrap();
        wait_for_exit(&mut input);

        // Two threads race, so the order is not fixed -- only that both land.
        let mut messages = vec![
            input.next_event().unwrap().message().unwrap().to_owned(),
            input.next_event().unwrap().message().unwrap().to_owned(),
        ];
        messages.sort();
        assert_eq!(messages, ["one", "two"]);
        assert!(input.next_event().is_none());
    }

    #[test]
    fn a_command_that_produces_nothing_is_not_an_error() {
        let mut input = CommandInput::new("true").unwrap();
        wait_for_exit(&mut input);
        assert!(input.has_exited());
        assert!(input.next_event().is_none());
        input.refresh().unwrap();
    }

    #[test]
    fn events_are_handed_out_in_the_order_they_were_written() {
        let mut input = CommandInput::new(format!("printf '%s\\n%s\\n' '{ONE}' '{TWO}'")).unwrap();
        wait_for_exit(&mut input);

        // One pipe, so no race: the queue keeps the command's own order,
        // whatever the timestamps say.
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        assert_eq!(input.next_event().unwrap().message(), Some("two"));
    }

    #[test]
    fn the_command_gets_no_stdin() {
        // stdin is null, so a command that reads it sees EOF instead of
        // competing with the TUI for the terminal.
        let mut input = CommandInput::new(format!(
            "if [ -z \"$(cat)\" ]; then printf '%s\\n' '{ONE}'; fi"
        ))
        .unwrap();
        assert_eq!(wait_for_event(&mut input).message(), Some("one"));
    }
}
