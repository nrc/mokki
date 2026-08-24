use std::collections::VecDeque;
use std::fmt;
use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;

use super::Input;
use crate::json::Event;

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
    errors: Vec<String>,
}

/// What a reader thread sends back: an event, or a problem reading the pipe.
enum Message {
    Event(Box<Event>),
    Error(String),
}

impl CommandInput {
    /// Spawns `cmd_line` under `sh -c` and starts reading its output.
    pub fn new(cmd_line: impl Into<String>) -> Result<CommandInput, Vec<String>> {
        let cmd_line = cmd_line.into();

        let mut child = Command::new("sh")
            .arg("-c")
            .arg(&cmd_line)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| vec![format!("could not run `{cmd_line}`: {e}")])?;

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
            errors: Vec::new(),
        })
    }

    /// Problems reported by the reader threads so far.
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Whether the command has finished. Events it already produced may still
    /// be queued.
    pub fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }

    /// Moves everything the reader threads have sent so far into the queue,
    /// without waiting for more.
    fn drain(&mut self) -> Vec<String> {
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
        self.errors.extend(errors.iter().cloned());
        errors
    }
}

/// Reads one pipe line by line, forwarding anything that looks like an event.
fn spawn_reader(pipe: impl Read + Send + 'static, name: &str, sender: Sender<Message>, cmd: &str) {
    let source = format!("`{cmd}` ({name})");
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let message = match line {
                Ok(line) => match serde_json::from_str::<Event>(&line) {
                    // Not every line is a log line, so non-events are dropped
                    // rather than reported.
                    Ok(event) if event.is_event_like() => Message::Event(Box::new(event)),
                    _ => continue,
                },
                Err(e) => Message::Error(format!("{source}: {e}")),
            };

            // The receiver is gone, so nobody is left to read the rest.
            if sender.send(message).is_err() {
                return;
            }
        }
    });
}

impl Input for CommandInput {
    fn refresh(&mut self) -> Result<(), Vec<String>> {
        let errors = self.drain();
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }

    fn next_event(&mut self) -> Option<Event> {
        self.drain();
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
        assert!(input.errors().is_empty());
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
}
