use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher as _};

use crate::Error;

/// A watch on the input files: a `()` goes down the channel whenever one of
/// them may have changed.
///
/// Nothing is said about *what* changed, and a message is a hint rather than a
/// promise: the reader rereads the files and works out for itself whether
/// anything is different -- see [`Session::input_changed`].
///
/// [`Session::input_changed`]: crate::session::Session::input_changed
pub struct Watcher {
    /// Held only so that the watch lasts as long as this does: dropping the
    /// underlying watcher is what stops it, and nothing here ever reads it.
    _inner: RecommendedWatcher,
}

impl Watcher {
    /// Start watching `paths`, with the channel the changes arrive on.
    ///
    /// The *directories* the files are in are what is watched, not the files:
    /// a log which is rotated, or a file an editor writes by renaming a new
    /// one over it, is a different file by the time it is written -- a watch
    /// on the path itself would be left pointing at what was replaced.
    pub fn new(paths: &[PathBuf]) -> Result<(Watcher, Receiver<()>), Error> {
        let (sender, receiver) = mpsc::channel();
        // What the directory's events are sifted with: everything else in the
        // directory is somebody else's file.
        let names: HashSet<OsString> = paths
            .iter()
            .map(PathBuf::as_path)
            .filter_map(file_name)
            .collect();

        let mut inner = notify::recommended_watcher(move |event| changed(event, &names, &sender))?;
        for dir in directories(paths) {
            // Non-recursive: the files are in these directories, not below
            // them, and a watch on a whole tree is a watch on a build.
            inner.watch(&dir, RecursiveMode::NonRecursive)?;
        }

        Ok((Watcher { _inner: inner }, receiver))
    }
}

/// The name a directory's events are matched against.
///
/// Names rather than whole paths: the events carry the path the operating
/// system knows the file by, which on macOS is under `/private` where we said
/// `/var`, and a file which has just been deleted cannot be canonicalized to
/// compare with at all.
fn file_name(path: &Path) -> Option<OsString> {
    path.file_name().map(ToOwned::to_owned)
}

/// The directories to watch for a set of files, each one once.
///
/// A path with no directory in it is a file in the working directory, which is
/// `.` rather than the empty path a bare `parent` gives.
fn directories(paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for path in paths {
        let dir = match path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_owned(),
            _ => PathBuf::from("."),
        };
        if seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }

    dirs
}

/// Pass on one of the directory's events, if it was about a file we are
/// watching.
///
/// An error from the watcher is passed on too, as a change: something happened
/// which we could not be told about properly, and rereading the files is both
/// what we would have done and the only way to find out.
fn changed(event: Result<Event, notify::Error>, names: &HashSet<OsString>, sender: &Sender<()>) {
    let ours = match &event {
        // Access events are reads and opens, which change nothing: a session
        // rereading its own files would otherwise wake itself.
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => false,
        Ok(event) => event.paths.iter().any(|p| is_watched(p, names)),
        Err(_) => true,
    };

    // The receiver is gone once the session has ended, which is nothing to
    // complain about: there is simply nobody left to tell.
    if ours {
        let _ = sender.send(());
    }
}

fn is_watched(path: &Path, names: &HashSet<OsString>) -> bool {
    path.file_name().is_some_and(|name| names.contains(name))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    /// How long a test waits for a change to arrive.
    ///
    /// Generous because the wait is on the operating system rather than on us:
    /// the backends coalesce events and deliver them on their own schedule --
    /// macOS's is measured in fractions of a second, not instants.
    const PATIENCE: Duration = Duration::from_secs(5);

    /// How long a test waits before deciding nothing is coming. Shorter than
    /// [`PATIENCE`] on purpose: every such test spends the whole of it.
    const IMPATIENCE: Duration = Duration::from_millis(500);

    /// A directory of this test's own, removed when it goes out of scope.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> TempDir {
            static COUNTER: AtomicUsize = AtomicUsize::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("sawmill-watch-test-{}-{n}", std::process::id()));
            fs::create_dir_all(&path).unwrap();
            TempDir(path)
        }

        fn write(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            fs::write(&path, contents).unwrap();
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_which_is_written_to_is_reported() {
        let dir = TempDir::new();
        let path = dir.write("a.log", "one\n");

        let (_watcher, changes) = Watcher::new(std::slice::from_ref(&path)).unwrap();
        fs::write(&path, "one\ntwo\n").unwrap();

        assert!(changes.recv_timeout(PATIENCE).is_ok());
    }

    #[test]
    fn a_file_which_is_replaced_is_reported() {
        // The point of watching the directory rather than the file: a log
        // which is rotated, or written by an editor, is a new file by the time
        // it is there to read, and a watch on the old one would have nothing
        // left to report.
        let dir = TempDir::new();
        let path = dir.write("a.log", "one\n");

        let (_watcher, changes) = Watcher::new(std::slice::from_ref(&path)).unwrap();
        let other = dir.write("a.log.new", "two\n");
        fs::rename(&other, &path).unwrap();

        assert!(changes.recv_timeout(PATIENCE).is_ok());
    }

    #[test]
    fn a_file_which_is_not_watched_is_not_reported() {
        // The directory is what is watched, so everything else in it arrives
        // here too and has to be sifted out -- a session started on one log in
        // a busy directory must not reread itself every time a neighbour moves.
        let dir = TempDir::new();
        let watched = dir.write("a.log", "one\n");

        let (_watcher, changes) = Watcher::new(std::slice::from_ref(&watched)).unwrap();
        dir.write("b.log", "two\n");

        assert!(changes.recv_timeout(IMPATIENCE).is_err());
    }

    #[test]
    fn several_files_in_one_directory_are_watched_through_one_watch() {
        let dir = TempDir::new();
        let a = dir.write("a.log", "one\n");
        let b = dir.write("b.log", "two\n");

        assert_eq!(directories(&[a.clone(), b.clone()]).len(), 1);

        let (_watcher, changes) = Watcher::new(&[a, b.clone()]).unwrap();
        fs::write(&b, "two\nthree\n").unwrap();

        assert!(changes.recv_timeout(PATIENCE).is_ok());
    }

    #[test]
    fn a_bare_filename_is_watched_in_the_working_directory() {
        // `parent` of a bare name is the empty path, which is not a directory
        // anything can be watched in.
        assert_eq!(directories(&[PathBuf::from("a.log")]), [PathBuf::from(".")]);
    }

    #[test]
    fn a_directory_which_is_not_there_cannot_be_watched() {
        let dir = TempDir::new();
        let missing = dir.0.join("nope").join("a.log");

        assert!(Watcher::new(std::slice::from_ref(&missing)).is_err());
    }

    #[test]
    fn the_watch_stops_when_the_watcher_is_dropped() {
        // What ends the thread rereading the input: the channel is closed from
        // this end when the program is on its way out.
        let dir = TempDir::new();
        let path = dir.write("a.log", "one\n");

        let (watcher, changes) = Watcher::new(std::slice::from_ref(&path)).unwrap();
        drop(watcher);

        assert!(changes.recv().is_err());
    }
}
