//! Reading the input again as it changes, on a thread of its own.
//!
//! The thread owns the input -- once the TUI has the terminal, nothing else
//! touches it -- and does the rereading and the model building off the view's
//! thread, taking the session only for as long as it takes to swap the new
//! model in. A reread of a large file must not hold the session while the user
//! is typing into it.

use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::Error;
use crate::data::model::Model;
use crate::input::Input;
use crate::session::{Reloaded, Session, view::ViewWaker};

/// How long to wait for a burst of changes to finish before reading.
///
/// A program writing its log lands as many notifications, and one reread
/// covers them all; this is how long a change waits to be shown, not how often
/// anything is done.
const DEBOUNCE: Duration = Duration::from_millis(50);

/// Read `input` into `session` each time `changes` says it has changed, until
/// the watch at the other end of `changes` is dropped.
///
/// The thread is left to run rather than joined: the watch is dropped when the
/// program is on its way out, which is what ends this, and there is nothing
/// left by then for anyone to wait for.
pub(crate) fn spawn(
    session: Arc<Mutex<Session>>,
    mut input: Box<dyn Input>,
    changes: Receiver<()>,
    waker: Arc<dyn ViewWaker>,
) {
    thread::spawn(move || {
        while changes.recv().is_ok() {
            // Everything which arrived while we were waiting out the burst is
            // the same news as the message which woke us.
            thread::sleep(DEBOUNCE);
            while changes.try_recv().is_ok() {}

            if reload(&session, input.as_mut()) {
                waker.wake();
            }
        }
    });
}

/// One reread: the model as the input now stands, handed to the session.
///
/// Returns whether anything on the screen moved, which is what says whether
/// the view is worth waking.
fn reload(session: &Mutex<Session>, input: &mut dyn Input) -> bool {
    // Every problem is worth reporting, and none of them stops the read: a
    // line half-written when we looked is an error now and an event next time.
    let errors = match input.refresh() {
        Ok(()) => Vec::new(),
        Err(Error::Multiple(errors)) => errors,
        Err(e) => vec![e],
    };

    let reloaded = match input.all_events() {
        // The whole of what the files now hold, rather than what has been
        // added to them: a file which was rewritten or cut short has events
        // which are no longer there to show, and only a model built again
        // from scratch leaves them out. Built here rather than under the
        // lock, which is the point of doing this on a thread at all.
        Some(events) => {
            let mut model = Model::new();
            for event in events {
                model.push(event);
            }
            model.finish();
            Reloaded::Whole(model)
        }
        // A source whose events are gone once they have been handed out -- a
        // command's output -- can only be added to. Nothing wakes this path
        // yet; see [`Input::all_events`].
        None => Reloaded::Added(std::iter::from_fn(|| input.next_event()).collect()),
    };

    session
        .lock()
        .expect("session lock poisoned")
        .input_changed(reloaded, errors)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{self, Sender};
    use std::time::Instant;

    use super::*;
    use crate::data::model::Model;
    use crate::input::{FileInput, InputSource};

    const LINE: &str = r#"{"level":"INFO","fields":{"message":"one"}}"#;

    /// How long a test waits for the thread to have done its work.
    ///
    /// Waited out in small steps rather than slept through: the thread has a
    /// [`DEBOUNCE`] to sit out before it reads, and a test which slept for
    /// exactly that would be a race.
    const PATIENCE: Duration = Duration::from_secs(5);

    /// A [`Waker`] which counts its pokes, standing in for the view.
    #[derive(Default)]
    struct Counter(AtomicUsize);

    impl ViewWaker for Counter {
        fn wake(&self) {
            self.0.fetch_add(1, Ordering::Release);
        }
    }

    impl Counter {
        fn count(&self) -> usize {
            self.0.load(Ordering::Acquire)
        }
    }

    /// A file of `lines`, in a directory of this test's own.
    struct TempFile(PathBuf);

    impl TempFile {
        fn new(contents: &str) -> TempFile {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("sawmill-reload-test-{}-{n}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            let file = TempFile(dir.join("a.log"));
            file.write(contents);
            file
        }

        fn write(&self, contents: &str) {
            fs::write(&self.0, contents).unwrap();
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    /// How long a test waits before deciding that what it is watching for is
    /// not going to happen. Shorter than [`PATIENCE`] on purpose: a test which
    /// expects nothing spends the whole of it, and it only has to outlast the
    /// [`DEBOUNCE`] the thread sits out before it reads.
    const IMPATIENCE: Duration = Duration::from_millis(500);

    /// Wait for `done` to come true, and say whether it did.
    fn until(done: impl Fn() -> bool) -> bool {
        waiting(PATIENCE, done)
    }

    /// Wait for `done` the shorter time, for the tests which expect it never
    /// to come true.
    fn never(done: impl Fn() -> bool) -> bool {
        waiting(IMPATIENCE, done)
    }

    fn waiting(patience: Duration, done: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + patience;
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }

        done()
    }

    /// A session and a thread reading `file` into it on demand, with the
    /// channel the demands go down and the wakes it sends.
    fn reloading(file: &TempFile) -> (Arc<Mutex<Session>>, Sender<()>, Arc<Counter>) {
        let input = FileInput::new(vec![file.0.clone()]).unwrap();
        let session = Arc::new(Mutex::new(Session::new(
            InputSource::Files(vec![file.0.clone()]),
            Model::new(),
            None,
        )));
        let waker = Arc::new(Counter::default());
        let (sender, changes) = mpsc::channel();
        spawn(
            Arc::clone(&session),
            Box::new(input),
            changes,
            Arc::clone(&waker) as Arc<dyn ViewWaker>,
        );

        (session, sender, waker)
    }

    fn events(session: &Mutex<Session>) -> usize {
        session.lock().unwrap().model.event_count()
    }

    #[test]
    fn a_change_is_read_into_the_session_and_the_view_is_woken() {
        let file = TempFile::new(LINE);
        let (session, changes, waker) = reloading(&file);
        // The file was read by `FileInput::new`, but the session was started
        // on an empty model, so the first reload is the first anything reaches
        // it.
        assert_eq!(events(&session), 0);

        file.write(&format!("{LINE}\n{LINE}\n"));
        changes.send(()).unwrap();

        assert!(until(|| waker.count() == 1), "the view should be woken");
        assert_eq!(events(&session), 2);
    }

    #[test]
    fn a_change_which_changed_nothing_does_not_wake_the_view() {
        // What keeps the screen still while the directory around the file is
        // busy: the watch cannot tell what happened, so this is where a false
        // alarm stops.
        let file = TempFile::new(LINE);
        let (session, changes, waker) = reloading(&file);

        changes.send(()).unwrap();
        assert!(until(|| events(&session) == 1));
        assert_eq!(waker.count(), 1);

        // Nothing written in between, so the second look finds what the first
        // one left.
        changes.send(()).unwrap();
        assert!(!never(|| waker.count() > 1), "woken for nothing");
    }

    #[test]
    fn a_burst_of_changes_is_read_once() {
        // A program writing its log lands as many notifications as it does
        // writes; one reread covers them all.
        let file = TempFile::new(LINE);
        let (session, changes, waker) = reloading(&file);

        for _ in 0..10 {
            changes.send(()).unwrap();
        }
        file.write(&format!("{LINE}\n{LINE}\n"));

        assert!(until(|| events(&session) == 2));
        assert!(until(|| waker.count() >= 1));
        // Not a count of one: the first message can be acted on before the
        // rest arrive, which is a second pass and not a bug. What matters is
        // that ten messages are not ten rereads.
        assert!(waker.count() < 10, "{} rereads", waker.count());
    }

    #[test]
    fn a_file_which_has_gone_away_is_reported_rather_than_ending_the_thread() {
        let file = TempFile::new(LINE);
        let (session, changes, waker) = reloading(&file);
        fs::remove_file(&file.0).unwrap();

        changes.send(()).unwrap();
        assert!(until(|| waker.count() == 1));
        let message = session
            .lock()
            .unwrap()
            .view_state
            .status
            .message
            .to_string();
        assert!(message.contains("a.log"), "{message}");

        // Still reading: the file can come back, and a rotated one does.
        file.write(LINE);
        changes.send(()).unwrap();
        assert!(until(|| events(&session) == 1));
    }

    #[test]
    fn the_thread_ends_when_the_watch_is_dropped() {
        let file = TempFile::new(LINE);
        let (session, changes, _waker) = reloading(&file);
        drop(changes);

        // Nothing to assert on the thread itself -- it is not joined -- so
        // this says the session is left alone once nothing can ask for it.
        assert!(!never(|| events(&session) > 0));
    }
}
