//! The session file: the parts of a session which outlive it -- the
//! [`State`](super::State), the
//! [`PersistedViewState`](super::view::PersistedViewState) beside it and the
//! [`History`](super::History) they came out of.
//!
//! Most of those types derive their serialization where they are declared.
//! What is here is the handful which do not: the ones the user types and reads
//! back, which are written into the session file the way they are written on
//! the command line -- `"level"`, `">="`, `"-"` -- rather than as the variant
//! names of an enum, so that a session file can be read and edited by whoever
//! wrote the lines in it.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};

use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{Error as _, Unexpected},
};

use crate::{
    Error,
    cmd::{Column, args::Symbol},
    session::{History, Order, State, history::Snapshot, view::PersistedViewState},
};

/// What the session file holds: where the session has been, and where it is
/// now.
///
/// The snapshot is kept beside the frames rather than as one of them because
/// it is not one: a frame is a state a line was run *from*, and the newest
/// state has had no line run from it yet. It is entry 0, whatever the history
/// is showing -- a walk is a look back, and what it is looking at is a frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionFile {
    /// Flattened, so the state and the screen it went with are the file's own
    /// top-level fields, as they were before they were one type.
    #[serde(flatten)]
    pub(crate) snapshot: Snapshot,
    pub(crate) history: History,
}

/// The session as [`write`] sends it, borrowed from the session being written.
///
/// A mirror of [`SessionFile`] rather than the thing itself: the file is
/// rewritten after every change -- including every step of a walk through the
/// history -- and copying the whole history to hand it to the serializer would
/// be the most of the work of saving.
#[derive(Debug, Serialize)]
pub(crate) struct SessionFileRef<'a> {
    pub(crate) state: &'a State,
    pub(crate) view_state: &'a PersistedViewState,
    pub(crate) history: &'a History,
}

/// Read a session back from `path`.
///
/// Every failure comes to the same thing for whoever asked: a session file
/// which is not there, which cannot be read and which is not a session all
/// leave them starting from nothing. The errors still say which it was, since
/// a file of someone else's JSON is a different mistake from a missing one.
pub(crate) fn read(path: &Path) -> Result<SessionFile, Error> {
    let json =
        fs::read_to_string(path).map_err(|e| Error::FileOpen(e, path.display().to_string()))?;
    // Not a `FileOpen`: the file was opened and read, and what is wrong is
    // what is in it, which is what `Json` is for. It says the line itself, so
    // only the column is left in what `serde_json` says.
    serde_json::from_str(&json).map_err(|e| {
        let message = e
            .to_string()
            .replace(&format!("line {} column", e.line()), "column");
        Error::Json(path.display().to_string(), e.line(), message)
    })
}

/// Write the session over whatever is at `path`.
///
/// Compact rather than pretty-printed: the file is rewritten after every
/// change, so it is written to be written often rather than to be read.
pub(crate) fn write(path: &Path, session: &SessionFileRef<'_>) -> Result<(), Error> {
    // Serializing a session cannot fail in practice -- it is derived all the
    // way down, with no map keyed by anything but a string -- so it is
    // reported as a failure to write the file rather than given a kind of its
    // own.
    let mut json = serde_json::to_string(session)
        .map_err(|e| Error::FileWrite(e.into(), path.display().to_string()))?;
    json.push('\n');

    // Written beside the session file and renamed over it, rather than into
    // it. The file is saved after every change, so a write which is
    // interrupted part way through is a write which is interrupted part way
    // through the user's work; a rename cannot be caught half done, so what is
    // at `path` is always a whole session -- this one or the one before it.
    let temp = with_suffix(path, ".tmp");
    fs::write(&temp, json).map_err(|e| Error::FileWrite(e, temp.display().to_string()))?;
    fs::rename(&temp, path)
        .map_err(|e| Error::FileWrite(e, format!("{} (from {})", path.display(), temp.display())))
}

/// How many backups of one session file there can be before there is nowhere
/// left to put another. High enough that nobody reaches it by clearing a
/// session, and low enough that a directory which cannot be written to is
/// reported rather than searched forever.
const MAX_BACKUPS: usize = 16;

/// Move the file at `path` aside, and say where it went.
///
/// `Ok(None)` where there was no file to move: a session cleared before it has
/// ever been saved loses nothing, so there is nothing to keep and nothing to
/// tell the user about.
///
/// The name is the file's own with `.bak` after it, numbered if that is taken
/// too -- clearing a session twice must not throw the first backup away, since
/// that is the one holding the work.
pub(crate) fn back_up(path: &Path) -> Result<Option<PathBuf>, Error> {
    if !path.exists() {
        return Ok(None);
    }

    let mut backup = with_suffix(path, ".bak");
    for n in 1..MAX_BACKUPS {
        if !backup.exists() {
            break;
        }
        backup = with_suffix(path, &format!(".bak.{n}"));
    }
    if backup.exists() {
        // Nothing went wrong with the file system, but there is still nowhere
        // to write the backup, which is what the caller has to be told.
        return Err(Error::FileWrite(
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("its first {MAX_BACKUPS} backups all exist"),
            ),
            path.display().to_string(),
        ));
    }

    // A rename rather than a copy: the file is about to be written over, so
    // what is wanted is the old one out of the way, and a rename cannot leave
    // half of it behind.
    fs::rename(path, &backup).map_err(|e| {
        Error::FileWrite(e, format!("{} (from {})", backup.display(), path.display()))
    })?;

    Ok(Some(backup))
}

/// `a/session.json` and `.bak` into `a/session.json.bak` -- after the
/// extension rather than in place of it, so that the name still says which
/// session file the backup is of.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Serialize something by the way it prints, for the types whose `Display`
/// impl is their spelling on a command line.
fn serialize_display<T: fmt::Display, S: Serializer>(value: &T, s: S) -> Result<S::Ok, S::Error> {
    s.collect_str(value)
}

impl Serialize for Column {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serialize_display(self, s)
    }
}

impl<'de> Deserialize<'de> for Column {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Column, D::Error> {
        let name = String::deserialize(d)?;
        Column::from_str(&name)
            .map_err(|_| D::Error::invalid_value(Unexpected::Str(&name), &"a column name"))
    }
}

impl Serialize for Symbol {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serialize_display(self, s)
    }
}

/// Every string is a symbol -- one which spells no operator is
/// [`Symbol::Unknown`], kept as it was typed -- so there is nothing to reject
/// here, just as there is nothing for [`Symbol::from_str`] to fail on.
impl<'de> Deserialize<'de> for Symbol {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Symbol, D::Error> {
        let text = String::deserialize(d)?;
        Ok(Symbol::from_str(&text).unwrap_or(Symbol::Unknown(text)))
    }
}

/// Written as its prefix in a `sort` argument, so ascending -- which is said
/// by saying nothing -- is the empty string.
impl Serialize for Order {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.prefix())
    }
}

impl<'de> Deserialize<'de> for Order {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Order, D::Error> {
        let prefix = String::deserialize(d)?;
        match prefix.as_str() {
            "" | "+" => Ok(Order::Ascending),
            "-" => Ok(Order::Descending),
            other => Err(D::Error::invalid_value(
                Unexpected::Str(other),
                &"`-` or `+` or an empty string",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::{
        TempDir,
        cmd::predicate::{Atom, Predicate, Range},
        input::InputSource,
        session::{History, State, ViewMode, view::PersistedViewState, view::StatusMessage},
    };

    /// A snapshot of a state with nothing to say about the screen it was on,
    /// which is what most of the tests here are pushing frames of.
    fn snapshot(state: State) -> Snapshot {
        Snapshot {
            state,
            view: PersistedViewState::default(),
        }
    }

    /// Round trip through the wire format rather than comparing to a literal,
    /// since what matters is that what is read back is what was written.
    fn round_trip<T>(value: &T) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        let json = serde_json::to_string(value).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    fn state() -> State {
        State {
            columns: vec![Column::Time, Column::Message],
            sort: vec![
                (Column::Level, Order::Descending),
                (Column::Time, Order::Ascending),
            ],
            filter: Some(Predicate::Binary(
                Box::new(Predicate::Atom(Atom::Column(Column::Level))),
                Symbol::Gte,
                Box::new(Predicate::Atom(Atom::Number(3.0.into()))),
            )),
            sort_filters: vec![Column::Span],
            search: Some("boom".to_owned()),
            search_context: 0,
            highlight: Some("bang".to_owned()),
            view: ViewMode::Spans,
            histogram: true,
            squash: crate::session::Squash {
                events: true,
                spans: true,
                unsquashed: Vec::new(),
            },
            equivalences: Default::default(),
        }
    }

    #[test]
    fn a_state_survives_the_round_trip() {
        assert_eq!(round_trip(&state()), state());
    }

    #[test]
    fn a_range_survives_the_round_trip() {
        // The one atom which holds others, and a `<<` filter is useless if
        // its range comes back as anything else -- a number end as a string
        // especially, since the two compare differently.
        let filter = Predicate::Binary(
            Box::new(Predicate::Atom(Atom::Column(Column::Line))),
            Symbol::Within,
            Box::new(Predicate::Atom(Atom::Range(Range {
                start: Box::new(Atom::Number((-1.5).into())),
                end: Box::new(Atom::String("10".to_owned())),
                inclusive: true,
            }))),
        );
        assert_eq!(round_trip(&filter), filter);
    }

    #[test]
    fn the_default_state_survives_the_round_trip() {
        assert_eq!(round_trip(&State::default()), State::default());
    }

    #[test]
    fn a_column_is_written_by_its_name() {
        assert_eq!(
            serde_json::to_string(&Column::Message).unwrap(),
            r#""message""#
        );
        assert_eq!(
            serde_json::from_str::<Column>(r#""message""#).unwrap(),
            Column::Message
        );
    }

    #[test]
    fn a_column_which_names_nothing_is_an_error() {
        assert!(serde_json::from_str::<Column>(r#""nonesuch""#).is_err());
    }

    /// Ascending is written by saying nothing, the way it is typed, so the
    /// empty string has to read back as a direction rather than as no
    /// direction at all.
    #[test]
    fn an_ascending_sort_is_written_as_an_empty_string() {
        assert_eq!(serde_json::to_string(&Order::Ascending).unwrap(), r#""""#);
        assert_eq!(
            serde_json::from_str::<Order>(r#""""#).unwrap(),
            Order::Ascending
        );
        assert_eq!(
            serde_json::from_str::<Order>(r#""+""#).unwrap(),
            Order::Ascending
        );
        assert_eq!(
            serde_json::from_str::<Order>(r#""-""#).unwrap(),
            Order::Descending
        );
    }

    #[test]
    fn an_operator_is_written_the_way_it_is_typed() {
        assert_eq!(serde_json::to_string(&Symbol::Gte).unwrap(), r#"">=""#);
        assert_eq!(
            serde_json::from_str::<Symbol>(r#"">=""#).unwrap(),
            Symbol::Gte
        );
    }

    /// A run of symbols spelling no operator is kept as it was typed rather
    /// than turned down, so that whoever rejects it can still say what it was.
    #[test]
    fn an_unknown_operator_is_kept_as_it_was_written() {
        assert_eq!(
            serde_json::from_str::<Symbol>(r#""<=>""#).unwrap(),
            Symbol::Unknown("<=>".to_owned())
        );
    }

    /// A state written by an older build has no field for something added
    /// since; what it does not mention is the default.
    #[test]
    fn a_state_missing_a_field_falls_back_to_the_default() {
        let state: State = serde_json::from_str(r#"{"search":"boom"}"#).unwrap();
        assert_eq!(state.columns, State::default().columns);
        assert_eq!(state.sort, State::default().sort);
        assert_eq!(state.filter, None);
        assert_eq!(state.search.as_deref(), Some("boom"));
    }

    #[test]
    fn a_view_state_survives_the_round_trip() {
        let view_state = PersistedViewState {
            shown_init_sidebar_msg: true,
            message: StatusMessage::Error("no such column".to_owned()),
        };
        let read_back = round_trip(&view_state);
        assert!(read_back.shown_init_sidebar_msg);
        assert_eq!(read_back.message, view_state.message);
    }

    #[test]
    fn a_history_survives_the_round_trip() {
        let mut history = History::new(InputSource::Files(vec!["a.log".into()]));
        history.push_frame(snapshot(State::default()), "filter level >= 3".to_owned());
        history.push_frame(
            Snapshot {
                state: state(),
                view: PersistedViewState {
                    shown_init_sidebar_msg: true,
                    message: StatusMessage::None,
                },
            },
            "search boom".to_owned(),
        );

        let read_back = round_trip(&history);
        assert_eq!(read_back.frames().len(), 2);
        assert_eq!(read_back.frames()[1].snapshot.state, state());
        assert_eq!(read_back.frames()[1].user_input, "search boom");
        assert_eq!(read_back.input.to_string(), "a.log");
    }

    /// The walk is part of the history: a session read back mid-walk is
    /// showing a frame, and one which forgot which would not know where it
    /// was.
    #[test]
    fn a_history_being_walked_keeps_its_place() {
        let mut history = History::new(InputSource::None);
        history.push_frame(snapshot(State::default()), "sort level".to_owned());
        history.push_frame(snapshot(state()), "search boom".to_owned());
        history.prev();
        assert_eq!(history.current_index(), Some(1));

        assert_eq!(round_trip(&history).current_index(), Some(1));
    }

    #[test]
    fn a_session_written_is_read_back() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        let mut history = History::new(InputSource::Files(vec!["a.log".into()]));
        history.push_frame(snapshot(State::default()), "search boom".to_owned());
        let view_state = PersistedViewState {
            shown_init_sidebar_msg: true,
            message: StatusMessage::None,
        };

        write(
            &path,
            &SessionFileRef {
                state: &state(),
                view_state: &view_state,
                history: &history,
            },
        )
        .unwrap();
        let read_back = read(&path).unwrap();
        assert_eq!(read_back.snapshot.state, state());
        assert!(read_back.snapshot.view.shown_init_sidebar_msg);
        assert_eq!(read_back.history.frames().len(), 1);
    }

    /// A file written before the view state was saved beside the state is
    /// still a session: what it does not say is what a session starts with.
    #[test]
    fn a_session_file_without_a_view_state_still_reads() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        std::fs::write(
            &path,
            r#"{"state":{},"history":{"input":"None","frames":[],"current":null}}"#,
        )
        .unwrap();

        let read_back = read(&path).unwrap();
        assert_eq!(read_back.snapshot.state, State::default());
        assert!(!read_back.snapshot.view.shown_init_sidebar_msg);
    }

    /// The snapshot is written flattened, so a file from before the state and
    /// the screen beside it were one type reads back unchanged -- in the
    /// frames as well as at the top level, which is where a session's work is.
    #[test]
    fn a_session_file_written_before_snapshots_still_reads() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        std::fs::write(
            &path,
            r#"{"state":{"search":"two"},"view_state":{"shown_init_sidebar_msg":true,"message":"None"},
                "history":{"input":"None","current":1,"frames":[
                  {"state":{},"view_state":{"shown_init_sidebar_msg":false,"message":"Init"},"user_input":"search one"},
                  {"state":{"search":"one"},"view_state":{"shown_init_sidebar_msg":true,"message":"None"},"user_input":"search two"}]}}"#,
        )
        .unwrap();

        let read_back = read(&path).unwrap();
        assert_eq!(read_back.snapshot.state.search.as_deref(), Some("two"));
        assert!(read_back.snapshot.view.shown_init_sidebar_msg);
        assert_eq!(read_back.history.frames().len(), 2);
        assert_eq!(read_back.history.frames()[0].user_input, "search one");
        assert_eq!(
            read_back.history.frames()[1]
                .snapshot
                .state
                .search
                .as_deref(),
            Some("one")
        );
        assert_eq!(
            read_back.history.frames()[1].snapshot.view.message,
            StatusMessage::None
        );
        // The walk it was saved in the middle of, which is read back with it.
        assert_eq!(read_back.history.current_index(), Some(1));
    }

    /// The file is written beside itself and renamed over, so nothing is left
    /// behind to be mistaken for a session -- or for a backup of one.
    #[test]
    fn writing_leaves_nothing_beside_the_session_file() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        let view_state = PersistedViewState::default();
        let history = History::new(InputSource::None);
        let file = SessionFileRef {
            state: &state(),
            view_state: &view_state,
            history: &history,
        };

        write(&path, &file).unwrap();
        // Written again, since the second write is the one which goes over a
        // file which is already there.
        write(&path, &file).unwrap();

        let mut names: Vec<String> = fs::read_dir(dir.path(""))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["session.json"]);
        assert_eq!(read(&path).unwrap().snapshot.state, state());
    }

    /// Both ways of failing name the file, since the message is all the user
    /// is given to find it by -- but they are different errors: one file was
    /// never opened, and the other holds something which is not a session.
    #[test]
    fn a_file_which_is_not_a_session_is_an_error_naming_it() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        let missing = read(&path).unwrap_err();
        assert!(matches!(missing, Error::FileOpen(..)));
        assert!(missing.to_string().contains("session.json"));

        std::fs::write(&path, "\nnot a session").unwrap();
        let malformed = read(&path).unwrap_err();
        assert!(matches!(malformed, Error::Json(..)));
        assert_eq!(
            malformed.to_string(),
            format!("{}:2: expected ident at column 2", path.display())
        );
    }

    /// Nothing to keep, so nothing is moved and nobody is told: a session
    /// cleared before it was ever saved loses nothing.
    #[test]
    fn there_is_nothing_to_back_up_before_anything_is_written() {
        let dir = TempDir::new();
        assert_eq!(back_up(&dir.path("session.json")).unwrap(), None);
    }

    /// The backup is named after the file it is of, extension and all, so that
    /// a directory of them says which session each one came from.
    #[test]
    fn a_backup_is_the_name_with_bak_after_it() {
        let dir = TempDir::new();
        let path = dir.path("session.json");
        std::fs::write(&path, "first").unwrap();

        let backup = back_up(&path).unwrap().unwrap();
        assert_eq!(backup, dir.path("session.json.bak"));
        // A rename, so the old file is out of the way rather than beside
        // itself.
        assert!(!path.exists());
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "first");
    }

    /// Backing up over the first backup would throw away the work it was taken
    /// to keep, so the numbers go on.
    #[test]
    fn later_backups_are_numbered_rather_than_written_over() {
        let dir = TempDir::new();
        let path = dir.path("session.json");

        for (n, text) in ["first", "second", "third"].iter().enumerate() {
            std::fs::write(&path, text).unwrap();
            let backup = back_up(&path).unwrap().unwrap();
            let expected = match n {
                0 => dir.path("session.json.bak"),
                n => dir.path(&format!("session.json.bak.{n}")),
            };
            assert_eq!(backup, expected);
        }

        assert_eq!(
            std::fs::read_to_string(dir.path("session.json.bak")).unwrap(),
            "first"
        );
        assert_eq!(
            std::fs::read_to_string(dir.path("session.json.bak.2")).unwrap(),
            "third"
        );
    }
}
