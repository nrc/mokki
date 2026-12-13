use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use super::Input;
use crate::data::json::Event;
use crate::{Error, unless_errors};

/// Runs a command and reads events from its output as they arrive.
///
/// The command is passed to `sh -c`, so shell syntax (quoting, pipes,
/// redirection) works. Its stdout and stderr are each read on their own
/// thread; lines that parse as tracing events are sent back, and anything else is
/// kept apart in an [`Output`] as the program's ordinary output, which is
/// interleaved with its logs.
///
/// [`next_event`](Input::next_event) never blocks. `None` means nothing has
/// arrived *yet*, not that the input is finished -- later calls return events
/// the command has produced in the meantime.
pub struct CommandInput {
    child: Child,
    /// Kills everything the command started once the pipe to it closes, which
    /// the system sees to however this process ends -- `kill -9` and a closed
    /// terminal included, where nothing here gets to run.
    #[cfg(unix)]
    watchdog: Child,
    receiver: Receiver<Event>,
    /// Problems reading the pipes, kept apart from the events so that a
    /// refresh can report them without having to read the events first.
    errors: Arc<Mutex<Vec<Error>>>,
    #[cfg(test)]
    output: Output,
}

/// How many lines of ordinary output are kept, stdout and stderr together. A
/// command which runs for as long as it is watched can print without end, so
/// the oldest go.
pub const OUTPUT_LIMIT: usize = 1000;

/// The pipe a line of output came down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pipe {
    Stdout,
    Stderr,
}

/// The ordinary output of whichever command was last started into it: the
/// lines which were not events, oldest first.
///
/// A handle, shared: a clone is the same lines. Filled by the reader threads
/// themselves rather than sent down the channel, since the channel is only
/// drained while the session reads events -- and output printed after that is
/// still wanted.
///
/// One outlives the commands started into it, so that whatever shows it goes
/// on showing the command run in place of the last; starting one empties it.
#[derive(Clone, Default)]
pub struct Output(Arc<Mutex<OutputLines>>);

/// What an [`Output`] holds.
#[derive(Default)]
pub struct OutputLines {
    /// Which command the lines are from, counted up as each is started.
    ///
    /// A command which has been replaced is killed, but its reader threads can
    /// still be emptying its pipes; a line from one of them carries the count
    /// its command was started with, and one which is out of date is dropped.
    generation: usize,
    pid: Option<u32>,
    lines: VecDeque<(Pipe, String)>,
    notify: Option<Notify>,
}

/// Called as a line of output arrives, from the thread which read it.
pub type Notify = Arc<dyn Fn() + Send + Sync>;

impl Output {
    pub fn lock(&self) -> MutexGuard<'_, OutputLines> {
        // A reader thread which panicked mid-push has left the lines whole, so
        // a poisoned lock is as good as any other.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl OutputLines {
    /// The process id of the command the lines are from, or `None` before
    /// one has been started into it.
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    pub fn lines(&self) -> impl Iterator<Item = (Pipe, &str)> {
        self.lines.iter().map(|(pipe, line)| (*pipe, line.as_str()))
    }

    /// Be told as each line or event arrives, from then on.
    pub fn set_notify(&mut self, notify: Notify) {
        self.notify = Some(notify);
    }

    /// Empty the lines for the command `pid`, and the count its lines are to
    /// carry.
    fn restart(&mut self, pid: u32) -> usize {
        self.generation += 1;
        self.pid = Some(pid);
        self.lines.clear();
        self.generation
    }

    /// Keep `line`, unless it is from a command which has been replaced. What
    /// to call to say so, if it was kept -- once the lock is let go, since
    /// whatever is told may well come and look.
    fn push(&mut self, generation: usize, pipe: Pipe, line: String) -> Option<Notify> {
        if generation != self.generation {
            return None;
        }
        if self.lines.len() == OUTPUT_LIMIT {
            self.lines.pop_front();
        }
        self.lines.push_back((pipe, line));
        self.notify.clone()
    }
}

impl CommandInput {
    /// Spawns `cmd_line` under `sh -c` and starts reading its output, into an
    /// [`Output`] of its own.
    #[cfg(test)]
    pub fn new(cmd_line: impl Into<String>) -> Result<CommandInput, Error> {
        CommandInput::with_output(cmd_line, None, Output::default())
    }

    /// Spawns `cmd_line` as [`new`](CommandInput::new) does, in `dir` if one
    /// is given, keeping its ordinary output in `output` in place of whatever
    /// was there.
    ///
    /// `output` is only emptied once the command has started, so one which
    /// cannot be leaves it as it was.
    pub fn with_output(
        cmd_line: impl Into<String>,
        dir: Option<&Path>,
        output: Output,
    ) -> Result<CommandInput, Error> {
        let cmd_line = cmd_line.into();
        let failed = |e| {
            let dir = dir.map_or(String::new(), |dir| format!(" in `{}`", dir.display()));
            Error::Command(e, format!("`{cmd_line}` could not be run{dir}"))
        };

        let mut command = Command::new("sh");
        command
            .arg("-c")
            .arg(&cmd_line)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(dir) = dir {
            command.current_dir(dir);
        }
        // The command is put in the watchdog's process group, which is what the
        // `kill` of 0 is sent to.
        #[cfg(unix)]
        let mut watchdog = {
            let watchdog = Command::new("sh")
                .args(["-c", "read _; kill -9 0"])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(failed)?;
            command.process_group(watchdog.id() as i32);
            watchdog
        };
        let spawned = command.spawn();
        #[cfg(unix)]
        if spawned.is_err() {
            let _ = watchdog.wait();
        }
        let mut child = spawned.map_err(failed)?;

        let (sender, receiver) = mpsc::channel();

        // Both pipes feed the same queue; `take` leaves `child` without them,
        // so the reader threads own them for as long as they run.
        let stdout = child.stdout.take().expect("stdout was piped");
        let stderr = child.stderr.take().expect("stderr was piped");
        let generation = output.lock().restart(child.id());
        let errors = Arc::default();
        let reader = |pipe| Reader {
            pipe,
            sender: sender.clone(),
            errors: Arc::clone(&errors),
            output: output.clone(),
            generation,
        };
        spawn_reader(stdout, reader(Pipe::Stdout));
        spawn_reader(stderr, reader(Pipe::Stderr));

        Ok(CommandInput {
            child,
            #[cfg(unix)]
            watchdog,
            receiver,
            errors,
            #[cfg(test)]
            output,
        })
    }

    /// Where the command's ordinary output is kept.
    #[cfg(test)]
    fn output(&self) -> &Output {
        &self.output
    }

    /// The process id of the shell the command runs in, which is the
    /// command's own when `sh` execs a simple one rather than forking it.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether the command has finished. Events it already produced may still
    /// be queued.
    #[cfg(test)]
    fn has_exited(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)))
    }
}

/// Where a reader thread puts what it reads.
struct Reader {
    pipe: Pipe,
    sender: Sender<Event>,
    errors: Arc<Mutex<Vec<Error>>>,
    output: Output,
    /// The count its command was started with; see [`OutputLines::generation`].
    generation: usize,
}

/// Reads one pipe line by line, forwarding anything that looks like an event
/// and keeping the rest as output.
fn spawn_reader(pipe: impl Read + Send + 'static, reader: Reader) {
    let Reader {
        pipe: name,
        sender,
        errors,
        output,
        generation,
    } = reader;
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines() {
            let line = match line {
                Ok(line) => line,
                Err(e) => {
                    errors
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(e.into());
                    continue;
                }
            };
            match serde_json::from_str::<Event>(&line) {
                Ok(event) if event.is_event_like() => {
                    // The receiver is gone, so nobody is left to read the rest.
                    if sender.send(event).is_err() {
                        return;
                    }
                    // Taken out before it is called, as in `push`.
                    let notify = output.lock().notify.clone();
                    if let Some(notify) = notify {
                        notify();
                    }
                }
                // Not every line is a log line, so non-events are kept as
                // output rather than reported.
                _ => {
                    let notify = output.lock().push(generation, name, line);
                    if let Some(notify) = notify {
                        notify();
                    }
                }
            }
        }
    });
}

impl Input for CommandInput {
    fn refresh(&mut self) -> Result<(), Error> {
        let errors =
            std::mem::take(&mut *self.errors.lock().unwrap_or_else(PoisonError::into_inner));
        unless_errors((), errors)
    }

    fn next_event(&mut self) -> Option<Event> {
        self.receiver.try_recv().ok()
    }
}

impl Drop for CommandInput {
    fn drop(&mut self) {
        // Nothing will read the command's output once this is gone, so stop it
        // and reap it rather than leaving a zombie behind.
        // `wait` closes the pipe to the watchdog first, which sets it off.
        #[cfg(unix)]
        let _ = self.watchdog.wait();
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

    /// A command which starts a `sleep`, and the process id of that. `; true`
    /// keeps the shell from execing `sleep` in its own place, so killing the
    /// shell alone would leave it running.
    #[cfg(unix)]
    fn sleeping() -> (CommandInput, String) {
        let input = CommandInput::new("sleep 1000 & echo $!; wait; true").unwrap();
        wait_for_output(&input, 1);
        let sleep = output(&input)[0].1.clone();
        assert!(is_running(&sleep));
        (input, sleep)
    }

    #[cfg(unix)]
    fn is_running(pid: &str) -> bool {
        let found = Command::new("ps").args(["-o", "stat=", "-p", pid]).output();
        let stat = String::from_utf8(found.unwrap().stdout).unwrap();
        // Dead but not yet reaped by whatever it was left to is stopped.
        !stat.trim().is_empty() && !stat.contains('Z')
    }

    #[cfg(unix)]
    fn wait_for_stop(pid: &str) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while is_running(pid) {
            assert!(Instant::now() < deadline, "`sleep` was left running");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(unix)]
    #[test]
    fn dropping_stops_what_the_command_started_too() {
        let (input, sleep) = sleeping();
        drop(input);
        wait_for_stop(&sleep);
    }

    #[cfg(unix)]
    #[test]
    fn what_the_command_started_is_stopped_when_this_process_is_killed() {
        // All that is left to happen then is the system closing the pipe. The
        // command must not hold a copy of it, or it would never close.
        let (mut input, sleep) = sleeping();
        drop(input.watchdog.stdin.take());
        wait_for_stop(&sleep);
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

    /// The output `input` has kept, as its lines and the pipe of each.
    fn output(input: &CommandInput) -> Vec<(Pipe, String)> {
        let output = input.output().lock();
        output.lines().map(|(p, l)| (p, l.to_owned())).collect()
    }

    fn out(line: &str) -> (Pipe, String) {
        (Pipe::Stdout, line.to_owned())
    }

    fn err(line: &str) -> (Pipe, String) {
        (Pipe::Stderr, line.to_owned())
    }

    /// Output arrives on the reader threads, as events do, so wait for it.
    fn wait_for_output(input: &CommandInput, lines: usize) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while input.output().lock().lines().count() < lines {
            assert!(Instant::now() < deadline, "timed out waiting for output");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn output_which_is_not_an_event_is_kept_with_its_pipe() {
        // Written one after the other, so that the order they land in is the
        // order they were written: the two pipes are read on two threads.
        let mut input = CommandInput::new(format!(
            "printf '%s\\n' 'out one' '{ONE}'; sleep 0.2; echo err >&2; sleep 0.2; echo 'out two'"
        ))
        .unwrap();
        wait_for_exit(&mut input);
        // The event is in the queue, not the output: it is kept once.
        assert_eq!(output(&input), [out("out one"), err("err"), out("out two")]);
        assert_eq!(input.next_event().unwrap().message(), Some("one"));
        assert_eq!(input.output().lock().pid(), Some(input.pid()));
    }

    #[test]
    fn output_is_kept_without_the_events_being_read() {
        // Output is kept by the reader threads themselves, whether or not
        // anything reads the events.
        let input = CommandInput::new("echo out").unwrap();
        wait_for_output(&input, 1);
        assert_eq!(output(&input), [out("out")]);
    }

    #[test]
    fn only_the_last_lines_of_output_are_kept_whichever_pipe_they_came_down() {
        // One more line than is kept, the last of them on stderr: the limit is
        // on the two together, so the first line is the one to go.
        let mut input =
            CommandInput::new(format!("seq 1 {OUTPUT_LIMIT}; sleep 0.2; echo err >&2")).unwrap();
        wait_for_exit(&mut input);
        let lines = output(&input);
        assert_eq!(lines.len(), OUTPUT_LIMIT);
        assert_eq!(lines[0], out("2"));
        assert_eq!(lines[OUTPUT_LIMIT - 1], err("err"));
    }

    #[test]
    fn a_command_started_into_an_output_empties_it() {
        let first = CommandInput::new("echo first; sleep 5").unwrap();
        wait_for_output(&first, 1);

        let second =
            CommandInput::with_output("echo second", None, first.output().clone()).unwrap();
        wait_for_output(&second, 1);
        assert_eq!(output(&second), [out("second")]);
        assert_eq!(second.output().lock().pid(), Some(second.pid()));
    }

    #[test]
    fn a_replaced_command_s_output_is_not_kept() {
        // The first command is still printing when the second is started into
        // its output, and its reader goes on reading until it is killed.
        let first = CommandInput::new("while true; do echo first; sleep 0.01; done").unwrap();
        wait_for_output(&first, 1);
        let second = CommandInput::with_output("sleep 5", None, first.output().clone()).unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(output(&second).is_empty(), "{:?}", output(&second));
    }

    #[test]
    fn a_command_which_cannot_start_leaves_the_output_alone() {
        let first = CommandInput::new("echo first").unwrap();
        wait_for_output(&first, 1);
        // An interior nul cannot be passed as an argument, so `sh` never runs.
        assert!(CommandInput::with_output("a\0b", None, first.output().clone()).is_err());
        assert_eq!(output(&first), [out("first")]);
    }

    #[test]
    fn a_line_of_output_is_told_of() {
        let output = Output::default();
        let told = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&told);
        output
            .lock()
            .set_notify(Arc::new(move || *counter.lock().unwrap() += 1));
        let input = CommandInput::with_output("echo a; echo b", None, output).unwrap();
        wait_for_output(&input, 2);
        // Told after the line is kept, so the count can trail it for a moment.
        let deadline = Instant::now() + Duration::from_secs(10);
        while *told.lock().unwrap() < 2 {
            assert!(Instant::now() < deadline, "not told of the output");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn an_event_is_told_of() {
        // What brings the view round to read the events the session has not
        // yet taken in -- which, unlike output, wait in the channel for it.
        let output = Output::default();
        let told = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&told);
        output
            .lock()
            .set_notify(Arc::new(move || *counter.lock().unwrap() += 1));
        let mut input =
            CommandInput::with_output(format!("printf '%s\\n' '{ONE}'"), None, output).unwrap();
        wait_for_event(&mut input);
        let deadline = Instant::now() + Duration::from_secs(10);
        while *told.lock().unwrap() < 1 {
            assert!(Instant::now() < deadline, "not told of the event");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn the_command_runs_in_the_directory_given() {
        let dir = crate::TempDir::new();
        let path = dir.0.canonicalize().unwrap();
        let input = CommandInput::with_output("pwd", Some(&path), Output::default()).unwrap();
        wait_for_output(&input, 1);
        assert_eq!(output(&input), [out(&path.display().to_string())]);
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
