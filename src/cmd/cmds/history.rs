use std::fmt::Write;

use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::placeholder_arg,
    },
    data::model::Model,
    input::InputSource,
    session::{
        Completion, History, Key, KeyPress, Scroll, Selection, Session, SidebarController,
        SidebarOverflow, State, View,
    },
};

/// The columns the entry number is written in, before the ` > `. Four, so that
/// the numbers line up under one another until a session has run a thousand
/// commands.
const NUMBER_WIDTH: usize = 4;

impl Command {
    pub const fn history() -> Self {
        Command {
            name: "history",
            aliases: &[],
            help: "Show and navigate session history.

`FRAME`: jump to a frame in history.

In the history side panel, use number keys to jump to a frame.
",
            signature: "history [FRAME]",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: show_history,
            complete_arg,
        }
    }
}

fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    _before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    placeholder_arg(index, arg, "<FRAME>")
}

fn show_history(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let number = match args.as_slice() {
        [] => None,
        [
            arg @ ParsedArg {
                kind: ParsedArgKind::Atom(Atom { text, .. }),
                ..
            },
        ] => match text.parse::<usize>() {
            Ok(number) => Some(number),
            Err(_) => return Err(arg.error(format!("Expected a frame number: found `{text}`"))),
        },
        [arg, ..] => {
            return Err(arg.error(format!("Expected a single frame number: found {arg}")));
        }
    };

    session
        .view_state
        .show_sidebar(Box::new(HistorySidebar::new()));
    // A number with no frame is said in the status bar rather than failing
    // the line: the side bar still opens, and shows which numbers there are.
    // After the side bar, so that the error is said over the hint it puts in
    // the status bar as it first opens.
    if let Some(number) = number
        && let Err(e) = session.goto_entry(number)
    {
        session.view_state.status.set_error(e.message().to_owned());
    }

    Ok(())
}

/// The side bar `history` opens: the states the session has been in, oldest
/// first, with the state it is in now at the foot of the list.
pub struct HistorySidebar {
    /// The list as it will be drawn, written out by
    /// [`refresh`](SidebarController::refresh) -- which is how it is filled in
    /// at all, since the command which opens the side bar cannot see the
    /// session's history.
    text: String,
}

impl HistorySidebar {
    pub fn new() -> Self {
        HistorySidebar {
            text: String::new(),
        }
    }
}

/// The line the selection sits on.
///
/// Every entry is two lines, in the order `render` writes them: the oldest
/// frame at the top, and now at the foot. Which entry is selected is the
/// history's own to say -- the walk moves under the side bar as well, since
/// shift and the arrows walk it from the command input, and the selection is
/// where the walk has got to rather than a second opinion about it.
fn selected_line(history: &History) -> usize {
    let entries = history.entry_count();
    2 * (entries - history.selected_entry().min(entries))
}

impl SidebarController for HistorySidebar {
    fn command(&self) -> &'static str {
        "history"
    }

    /// Drawn from the newest state rather than the one on the screen, so that
    /// walking does not rewrite the entry the walk started from.
    fn refresh(
        &mut self,
        _model: &Model,
        history: &History,
        newest: &State,
        _shown: &State,
        view: &dyn View,
    ) {
        self.text = render(history, newest);
        // The entry's number is what is marked, padding and all, so that the
        // mark is a block in the column the numbers make rather than a ragged
        // one around each of them.
        view.set_sidebar_selection(Some(Selection {
            line: selected_line(history),
            columns: 0..NUMBER_WIDTH,
        }));
    }

    /// Two lines to an entry, so a line too wide for the panel is cut short:
    /// wrapped, the rest of a long command would read as an entry of its own.
    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Truncate
    }

    /// The history is a list to walk, so the keys go to it as it opens rather
    /// than after a ctrl-tab.
    fn takes_focus(&self) -> bool {
        true
    }

    fn title(&self) -> String {
        "History".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    /// The keys which move the selection, which is the same thing as walking
    /// the session's history: the state under the panel changes with it, as it
    /// does for shift and the arrows at the command input.
    ///
    /// Shift is nothing to do with it here -- the arrows alone are the panel's
    /// once it has the focus -- so shift and an arrow does what the arrow
    /// does, which is what a user coming from the command input will press.
    fn on_press(&mut self, key: KeyPress, session: &mut Session, view: &dyn View) {
        // Read from the session, which is where the selection lives: the side
        // bar is drawing the walk rather than keeping one of its own.
        let frames = session.history().entry_count();
        let selected = session.history().selected_entry();
        let to = match key.key {
            // A digit jumps straight to that entry, which is what the numbers
            // down the side of the panel are for.
            Key::Char(c) if c.is_ascii_digit() => {
                let number = usize::from(c as u8 - b'0');
                // Past the oldest frame there is nothing to jump to, and a key
                // with nothing to do is left alone rather than reported.
                if number > frames {
                    return;
                }
                number
            }
            // Up the panel is back in time, since the oldest entry is at the
            // top; both ends stop rather than wrap round.
            key => {
                let Some(by) = Scroll::from_key(key) else {
                    return;
                };
                let down = by.step(
                    frames - selected,
                    frames + 1,
                    |i| 2 * i,
                    view.sidebar_height(),
                );
                frames - down
            }
        };
        if to != selected {
            session.select_history(to, view);
        }
    }
}

/// The list the panel draws: an entry for every frame, oldest first, and the
/// state the session is in now last.
///
/// The numbers count back from that one -- 0 is now, 1 is the frame the last
/// command was run from -- so an entry's number is how far back it is, and
/// stays what it was as the list grows underneath it.
///
/// An entry's line is the one which left the session in the state the entry
/// stands for, rather than the one run from it, so that the line and the
/// summary under it are two halves of the same thing: what the line did. A
/// frame keeps the state from before its own line ran, so that is the line of
/// the frame before it; see [`History::input_into`].
///
/// The oldest entry is where the session started, which nothing was run to
/// reach, so its line is empty. Now is the one entry whose state is not in a
/// frame -- it is the session's own -- so it is handed in.
fn render(history: &History, state: &State) -> String {
    let mut result = String::new();
    let frames = history.frames();
    for (i, frame) in frames.iter().enumerate() {
        entry(
            &mut result,
            frames.len() - i,
            history.input_into(i),
            &frame.snapshot.state.summary(),
        );
    }
    entry(
        &mut result,
        0,
        history.input_into(frames.len()),
        &state.summary(),
    );

    result
}

/// One entry: its number and the line which left the session in that state,
/// and the summary of the state under them.
fn entry(out: &mut String, number: usize, input: &str, summary: &str) {
    if !out.is_empty() {
        out.push('\n');
    }
    // The summary is indented to start under the `>`, so that the two lines
    // read as one entry and the numbers stand out in the column to the left of
    // both. `write!` to a `String` cannot fail.
    let _ = write!(out, "{number:>NUMBER_WIDTH$} > {input}");
    let _ = write!(out, "\n{:indent$}{summary}", "", indent = NUMBER_WIDTH + 1);
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::session::Blind;
    use crate::{cmd::cmds::exec_args, data::model::Model, input::InputSource};

    /// A session with `lines` run and the history side bar open, with the view
    /// which has been watching it.
    fn opened(lines: &[&str]) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        for line in lines {
            session.handle_input(line, &view);
        }
        session.handle_input("history", &view);

        (session, view)
    }

    /// Run `lines` against a session, and give back what the history side bar
    /// shows afterwards.
    fn panel(lines: &[&str]) -> String {
        let (session, _) = opened(lines);

        panel_of(&session)
    }

    #[test]
    fn history_opens_a_side_bar_which_names_itself() {
        let view = exec_args(&Command::history(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert_eq!(sidebar.title(), "History");
        // It is the side bar the keys go to as it opens, unlike `help`, and
        // its lines are a list rather than a page.
        assert!(sidebar.takes_focus());
        assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
        // Showing a side bar is the whole of what it does.
        assert!(!view.terminate);
    }

    #[test]
    fn a_session_which_has_run_nothing_shows_where_it_is_now() {
        // Entry 0 is the state the session is in, which is there whatever the
        // history holds -- an empty panel would read as a side bar which had
        // failed to fill itself in. `history` itself is not in the list: it
        // changes nothing to walk back to.
        assert_eq!(panel(&[]), "   0 > \n     Showing all events");
    }

    #[test]
    fn the_frames_are_listed_oldest_first_and_numbered_back_from_now() {
        // Two commands, so two frames: 2 is the state the session started in
        // and 1 is what the first command left. `history` is not among them --
        // it changes nothing, so it is nothing to walk back to.
        //
        // Each entry's line is the one which left it in that state, so the
        // oldest has none -- the session started there -- and now has the line
        // which ran last.
        let shown = panel(&["search one", "search two"]);
        assert_eq!(
            shown,
            "   2 > \n\
             \x20    Showing all events\n\
             \x20  1 > search one\n\
             \x20    Search: \"one\"\n\
             \x20  0 > search two\n\
             \x20    Search: \"two\""
        );
    }

    #[test]
    fn an_entry_is_a_line_for_the_command_and_a_line_for_the_state() {
        // The number is right aligned in four columns and the summary starts
        // under the `>`, so a list of them reads as two columns however wide
        // the numbers get.
        let mut out = String::new();
        entry(&mut out, 7, "sort time", "Showing all events");
        assert_eq!(out, "   7 > sort time\n     Showing all events");
        // The `>` is the sixth column, and so is the first character of the
        // summary.
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0].find('>'), Some(5));
        assert_eq!(lines[1].find("Showing"), Some(5));
    }

    #[test]
    fn a_summary_says_what_the_state_of_that_frame_showed() {
        // Not the state the session is in now: the point of the list is what
        // each command left behind, and the summary is worked out again from
        // the frame's own state.
        let shown = panel(&["filter level == info", "search one"]);
        // Entry 2 is where the session started and entry 1 is what the filter
        // left: each says what it showed rather than what is on the screen
        // now, under the line which left it that way.
        assert!(
            shown.contains("   2 > \n     Showing all events"),
            "{shown}"
        );
        assert!(shown.contains("   1 > filter level == info"), "{shown}");
        // The filter prints itself, so what this pins down is that the line
        // is the frame's own summary and is indented like every other.
        assert!(shown.contains("\n     Filter: "), "{shown}");
    }

    /// Press a key on whatever side bar the session is showing.
    fn press(session: &mut Session, view: &Blind, key: Key, shift: bool) {
        session.press(
            KeyPress {
                key,
                ctrl: false,
                shift,
            },
            view,
        );
    }

    /// The number of the entry the side bar has the selection on, read off the
    /// line the view was told to mark -- which is the line the user sees.
    fn selected(session: &Session, view: &Blind) -> usize {
        let line = view
            .0
            .borrow()
            .as_ref()
            .expect("the history always has a selection")
            .line;
        let view_state = session.view_state();
        let text = view_state
            .side_bar
            .as_ref()
            .expect("the side bar `history` opens")
            .display();
        let row = text.lines().nth(line).expect("the selected line");

        row.trim_start()
            .split(' ')
            .next()
            .expect("the entry's number")
            .parse()
            .expect("the entry's number")
    }

    /// What the history side bar is showing.
    fn panel_of(session: &Session) -> String {
        session
            .view_state()
            .side_bar
            .as_ref()
            .expect("the side bar `history` opens")
            .display()
    }

    /// What the status bar says the session is showing, and what it has to
    /// say about the line which left it showing that.
    fn showing(session: &Session) -> String {
        let status = &session.view_state().status;
        format!("{}\n{}", status.summary(), status.message())
    }

    #[test]
    fn the_selection_starts_on_the_entry_the_session_is_at() {
        // Nowhere in the history: the session is at the newest end of it,
        // which is entry 0.
        let (session, view) = opened(&["search one"]);
        assert_eq!(selected(&session, &view), 0);
        assert_eq!(session.history_indicator(), None);

        // Already walking when the side bar opens: the selection is where the
        // walk has got to, rather than starting again from now.
        let (mut session, view) = opened(&["search one", "search two"]);
        session.history_prev(&view);
        session.handle_input("history", &view);
        assert_eq!(selected(&session, &view), 1);
    }

    #[test]
    fn home_and_end_walk_to_the_oldest_entry_and_back_to_now() {
        // Up the panel is back in time, so home is the oldest entry rather
        // than entry 0.
        let (mut session, view) = opened(&["search one", "search two"]);
        press(&mut session, &view, Key::Home, false);
        assert_eq!(selected(&session, &view), 2);
        assert!(
            showing(&session).contains("Showing all events"),
            "{}",
            showing(&session)
        );
        press(&mut session, &view, Key::End, false);
        assert_eq!(selected(&session, &view), 0);
        // A page with no side panel to measure is one line, which is half an
        // entry: still a whole entry moved.
        press(&mut session, &view, Key::PageUp, false);
        assert_eq!(selected(&session, &view), 1);
    }

    #[test]
    fn up_and_down_move_the_selection_and_walk_the_history_with_it() {
        // The state under the panel changes as the selection does: picking an
        // entry is what walking the history is, not a mark beside it.
        let (mut session, view) = opened(&["search one", "search two"]);
        assert!(
            showing(&session).contains("Search: \"two\""),
            "{}",
            showing(&session)
        );

        press(&mut session, &view, Key::Up, false);
        assert_eq!(selected(&session, &view), 1);
        assert!(
            showing(&session).contains("Search: \"one\""),
            "{}",
            showing(&session)
        );

        // And the input panel's own account of the walk, which is drawn from
        // the session rather than from the side bar.
        // The line which left the session showing this, which is the one the
        // panel has against the entry as well.
        assert_eq!(
            session.history_indicator(),
            Some(("search one".to_owned(), 2, 2))
        );

        press(&mut session, &view, Key::Up, false);
        assert_eq!(selected(&session, &view), 2);
        assert!(
            showing(&session).contains("Showing all events"),
            "{}",
            showing(&session)
        );

        press(&mut session, &view, Key::Down, false);
        assert_eq!(selected(&session, &view), 1);
        assert!(
            showing(&session).contains("Search: \"one\""),
            "{}",
            showing(&session)
        );
    }

    #[test]
    fn walking_does_not_rewrite_the_entry_the_walk_started_from() {
        // Entry 0 stands for the newest end of the session, which a walk does
        // not move: what it puts on the screen is a frame, and the state it
        // started from is kept to come back to. A summary which followed the
        // screen would say the same as the entry the selection is on.
        let (mut session, view) = opened(&["search one", "search two"]);
        assert!(panel_of(&session).ends_with("   0 > search two\n     Search: \"two\""));

        press(&mut session, &view, Key::Up, false);
        assert_eq!(selected(&session, &view), 1);
        // The screen has gone back to what the first search showed ...
        assert!(showing(&session).contains("Search: \"one\""));
        // ... and the list still says what the session came back to.
        assert!(
            panel_of(&session).ends_with("   0 > search two\n     Search: \"two\""),
            "{}",
            panel_of(&session)
        );
    }

    #[test]
    fn a_line_run_after_walking_back_replaces_what_came_after_it() {
        // The frames in front of the walk are where the session was going
        // before the user went back, and the new line is somewhere else: they
        // go, and what is left is the way the session really came, with the
        // new line at the end of it.
        //
        // The frame walked to goes as well. It holds the state the new line is
        // running from -- which the new frame holds too -- and the line it
        // keeps is the one just abandoned, so keeping it would list that state
        // twice under a line the session did not take.
        let (mut session, view) = opened(&["search one", "search two"]);
        press(&mut session, &view, Key::Up, false);
        session.handle_input("search three", &view);

        assert_eq!(
            panel_of(&session),
            "   2 > \n\
             \x20    Showing all events\n\
             \x20  1 > search one\n\
             \x20    Search: \"one\"\n\
             \x20  0 > search three\n\
             \x20    Search: \"three\""
        );
        // And the walk is over: the session is at the newest end of its
        // history again, which is where the new line left it.
        assert_eq!(session.history_indicator(), None);
        assert_eq!(selected(&session, &view), 0);
    }

    #[test]
    fn the_selection_stops_at_both_ends_of_the_list() {
        // And keeps no debt at either end: a key pressed past the last entry
        // must not have to be undone before the next one moves anything.
        let (mut session, view) = opened(&["search one"]);
        for _ in 0..3 {
            press(&mut session, &view, Key::Up, false);
        }
        assert_eq!(selected(&session, &view), 1);

        for _ in 0..3 {
            press(&mut session, &view, Key::Down, false);
        }
        assert_eq!(selected(&session, &view), 0);
        // Back where it started, which is not walking the history at all.
        assert_eq!(session.history_indicator(), None);
    }

    #[test]
    fn shift_and_an_arrow_does_what_the_arrow_does() {
        // Shift and the arrows walk the history from the command input, so a
        // user who moves the focus here and keeps pressing them must not find
        // that they have stopped working.
        let (mut session, view) = opened(&["search one", "search two"]);
        press(&mut session, &view, Key::Up, true);
        assert_eq!(selected(&session, &view), 1);
        press(&mut session, &view, Key::Down, true);
        assert_eq!(selected(&session, &view), 0);
    }

    #[test]
    fn a_digit_jumps_straight_to_that_entry() {
        let (mut session, view) = opened(&["search one", "search two"]);
        press(&mut session, &view, Key::Char('2'), false);
        assert_eq!(selected(&session, &view), 2);
        assert!(showing(&session).contains("Showing all events"));

        press(&mut session, &view, Key::Char('0'), false);
        assert_eq!(selected(&session, &view), 0);
        assert!(showing(&session).contains("Search: \"two\""));

        // A digit past the oldest entry names nothing, so it does nothing --
        // it is a key with no frame behind it rather than a mistake to report.
        press(&mut session, &view, Key::Char('9'), false);
        assert_eq!(selected(&session, &view), 0);
    }

    #[test]
    fn the_command_takes_a_frame_to_go_to() {
        // The side bar opens on that entry, and the session is walked to it:
        // `history 2` is the same as opening the side bar and pressing 2.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("search one", &view);
        session.handle_input("search two", &view);
        session.handle_input("history 2", &view);

        assert_eq!(selected(&session, &view), 2);
        assert!(showing(&session).contains("Showing all events"));
    }

    #[test]
    fn a_frame_which_is_not_there_is_reported_rather_than_guessed_at() {
        // The side bar still opens: the number was wrong, and the list of
        // frames is what says what the right ones are.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("search one", &view);
        session.handle_input("history 7", &view);

        assert!(session.has_sidebar());
        assert_eq!(selected(&session, &view), 0);
        assert!(
            showing(&session).contains("no frame 7 in the history"),
            "{}",
            showing(&session)
        );
    }

    #[test]
    fn a_frame_which_is_not_there_is_reported_over_an_empty_table() {
        // A table the search has emptied has a message of its own, saying why
        // there is nothing in it -- but the table is there to be seen, and the
        // mistake in the line is not, unless it is said.
        let model = Model::from_lines([r#"{"level":"INFO","fields":{"message":"a"}}"#]);
        let mut session = Session::new(InputSource::None, model, None);
        let view = Blind::default();
        session.handle_input("search nothing", &view);
        session.handle_input("history 7", &view);

        assert!(
            showing(&session).contains("no frame 7 in the history"),
            "{}",
            showing(&session)
        );
    }

    #[test]
    fn a_word_which_is_no_frame_number_is_pointed_at() {
        let Err(error) = exec_args(&Command::history(), "zzz") else {
            panic!("`zzz` is no frame number");
        };
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        assert_eq!(e.span(), (0, 3));
        assert_eq!(error.message(), "Expected a frame number: found `zzz`");
    }

    #[test]
    fn the_list_follows_the_session_while_the_side_bar_is_open() {
        // The side bar outlives the command which opened it, so a list taken
        // once would be wrong by the next command: it is written again from
        // the session every time the session changes.
        let mut session = Session::new(InputSource::None, Model::new(), None);
        let view = Blind::default();
        session.handle_input("history", &view);
        let before = session.view_state().side_bar.as_ref().unwrap().display();
        assert!(!before.contains("search"), "{before}");

        session.handle_input("search one", &view);
        let after = session.view_state().side_bar.as_ref().unwrap().display();
        assert!(after.contains("search one"), "{after}");
    }
}
