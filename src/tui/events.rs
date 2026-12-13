use ratatui::crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use std::sync::Arc;

use super::Tui;
use super::main_panel::{rows_of, table_lines};
use super::prompt::Action;
use super::span_tree::window_line;
use crate::cmd::predicate::Predicate;
use crate::data::display::{self, DataKind};
use crate::session::{CurrentSelection, Key, Scroll, View, ViewMode};
use std::mem::take;

/// The scroll `key` asks for in the main panel: read as a side bar's keys are,
/// so that the same keys move both panels the same way.
fn scroll_of(key: KeyEvent) -> Option<Scroll> {
    key_press(key).and_then(Scroll::from_key)
}

/// A key press in the terminal's terms, as the session's.
///
/// `None` for a key the session has no name for -- a function key, say: a side
/// bar can only act on the keys it can be told about, so one it could not be
/// told about is not sent at all.
fn key_press(key: KeyEvent) -> Option<Key> {
    Some(match key.code {
        KeyCode::Char(c) => Key::Char(c),
        KeyCode::Up => Key::Up,
        KeyCode::Down => Key::Down,
        KeyCode::Left => Key::Left,
        KeyCode::Right => Key::Right,
        KeyCode::PageUp => Key::PageUp,
        KeyCode::PageDown => Key::PageDown,
        KeyCode::Home => Key::Home,
        KeyCode::End => Key::End,
        KeyCode::Enter => Key::Enter,
        KeyCode::Tab => Key::Tab,
        KeyCode::BackTab => Key::BackTab,
        KeyCode::Backspace => Key::Backspace,
        KeyCode::Delete => Key::Delete,
        _ => return None,
    })
}

/// Which panel the user's keys go to.
///
/// The variants are in the order the panels are drawn around the screen -- the
/// main panel on the left, the side panel on the right of it, the command
/// input along the bottom -- so stepping forwards through them is stepping
/// clockwise.
///
/// The status bar is not here: it shows what the session has to say and takes
/// nothing back, so a focus which stopped there would be a step which did
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Focus {
    Main,
    Side,
    Input,
}

impl Focus {
    /// The panels which can hold the focus, clockwise, given whether the side
    /// panel is on the screen.
    ///
    /// A panel which is not drawn is not in the ring: the focus would be on
    /// something the user cannot see.
    fn ring(side_panel: bool) -> &'static [Focus] {
        if side_panel {
            &[Focus::Main, Focus::Side, Focus::Input]
        } else {
            &[Focus::Main, Focus::Input]
        }
    }

    /// Which function key to use to shift focus to a panel.
    fn key(self) -> u8 {
        match self {
            Focus::Main => 1,
            Focus::Input => 2,
            Focus::Side => 3,
        }
    }
}

impl Tui {
    /// Handle a key the command input has the focus for, and do whatever it
    /// asks of the session.
    ///
    /// `invalidate` deliberately takes no lock, so handing the session to
    /// itself here cannot deadlock against the guard this holds.
    fn handle_prompt_key(&mut self, key: KeyEvent) {
        match self.prompt.handle_key(key) {
            Some(Action::Submit(line)) => self.session().handle_input(&line, self),
            Some(Action::Complete(line)) => {
                let completion = self.session().complete(&line);
                self.prompt.complete_with(completion);
            }
            // Esc leaves the history before it closes the side bar: the walk
            // is the thing the user is in the middle of, and the side bar is
            // still one more esc away.
            Some(Action::Close) => {
                if self.history.is_some() {
                    self.session().history_reset(self);
                } else {
                    self.session().close();
                }
            }
            // The anchor is the session's part of a walk the prompt does the
            // rest of: where the session's history has been walked to is where
            // the lines already run are read from; see `Prompt::recall_prev`.
            Some(Action::RecallPrev) => {
                let anchor = self.anchor();
                self.prompt.recall_prev(anchor.as_deref());
            }
            Some(Action::RecallNext) => {
                let anchor = self.anchor();
                self.prompt.recall_next(anchor.as_deref());
            }
            None => {}
        }
    }

    /// Handle a key while the user is being asked whether to run the saved
    /// command: only an answer does anything.
    fn handle_confirm_key(&mut self, key: KeyEvent) {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }
        match key.code {
            KeyCode::Char('y' | 'Y') => self.session().answer_run(true),
            KeyCode::Char('n' | 'N') => self.session().answer_run(false),
            KeyCode::Char('x' | 'X') => self.session().exit(),
            _ => {}
        }
    }

    /// The line which ran the frame the session's history has been walked to,
    /// or `None` when it is not being walked.
    fn anchor(&self) -> Option<String> {
        self.history.as_ref().map(|(line, _, _)| line.clone())
    }

    /// Move the focus one panel round the screen, clockwise or back.
    ///
    /// The ring is read fresh each time, since the side panel comes and goes:
    /// a focus which is no longer in it -- the side bar closed while it held
    /// the focus -- starts again from the front rather than being stepped on
    /// from nowhere.
    fn shift_focus(&mut self, clockwise: bool) {
        let ring = Focus::ring(self.shown.borrow().side_bar.is_some());
        let index = ring.iter().position(|f| *f == self.focus).unwrap_or(0);
        // Stepping back is `+ len - 1` rather than `- 1`, which would underflow
        // at the first panel instead of wrapping to the last.
        let step = if clockwise { 1 } else { ring.len() - 1 };
        self.focus = ring[(index + step) % ring.len()];
    }

    /// Hand a key to the spans view's tree: up and down move through it;
    /// right steps the span on through collapsed, its spans
    /// and its events, and left steps it back, with shift the spans inside
    /// it as well -- and they move the window, past the deepest level or back
    /// up from the top. Tab is right for every span on show with the same
    /// name, and shift-tab is shift-right for them.
    fn tree_key(&mut self, key: KeyEvent, tree: &display::Tree) {
        let all = key.modifiers.contains(KeyModifiers::SHIFT);
        self.spans_moved = Some(SpansMoved::Tree);
        let page = self.body_height.get();
        let mut shift = None;
        match key.code {
            KeyCode::Left => shift = self.span_nav.collapse(tree, all),
            KeyCode::Right => shift = self.span_nav.expand(tree, all, false),
            KeyCode::Tab => shift = self.span_nav.expand(tree, false, true),
            KeyCode::BackTab => shift = self.span_nav.expand(tree, true, true),
            _ => {
                if let Some(by) = scroll_of(key) {
                    self.span_nav.step(tree, by, page)
                }
            }
        }
        // Run as a line, as a side bar's pick is: the window is the filter's,
        // and moving it is a frame in the history like any other filter.
        if let Some(shift) = shift {
            let mut session = self.session();
            let line = shift.line(tree, session.state.filter.clone());
            session.handle_input(&line, self);
        }
    }

    /// Un-squash the selected row, or squash again what the last key
    /// un-squashed.
    fn toggle_squashed(&mut self, unsquashed: Vec<CurrentSelection>) {
        // The tree leads a side bar of spans, as for any other key to it.
        self.spans_moved = Some(SpansMoved::Tree);
        if !unsquashed.is_empty() {
            return self.session().unsquash(&unsquashed, false, self);
        }
        let rows = match self.shown_tree() {
            Some(tree) => self.span_nav.squashed(&tree),
            None => self.squashed_row().into_iter().collect(),
        };
        if !rows.is_empty() {
            self.session().unsquash(&rows, true, self);
            self.unsquashed = rows;
        }
    }

    /// The spans view's tree, when that is what the main panel shows.
    fn shown_tree(&self) -> Option<Arc<display::Tree>> {
        match &self.shown.borrow().content.kind {
            DataKind::Tree(tree) => Some(Arc::clone(tree)),
            _ => None,
        }
    }

    /// Move the selection in the events or grouped view, which the panel is
    /// scrolled to follow as it is drawn.
    fn step_selected(&mut self, by: Scroll) {
        let shown = self.shown.borrow();
        let rows = rows_of(&table_lines(&shown.content.kind));
        let page = usize::from(self.body_height.get());
        let to = by.step(self.selected_row(&rows), rows.len(), |i| rows[i].0, page);
        if let Some((_, event)) = rows.get(to) {
            self.selected = (*event, to);
        }
    }

    /// Select a span or event a side bar has picked, saying so where it is not
    /// on show to be selected.
    ///
    /// In the spans view, since what is picked is in a span, and a span's
    /// detail is only ever shown with that view.
    fn select_item(&mut self, item: CurrentSelection) {
        if !self.select_in_tree(item) {
            let status = &mut self.session().view_state.status;
            status.set_message("Not shown in the main panel, so cannot be selected".to_owned());
        }
    }

    /// Select `item` in the spans view, switching to it and moving its window
    /// as need be: run as lines, as any change to either is.
    fn select_in_tree(&mut self, item: CurrentSelection) -> bool {
        let session = self.session();
        let Some(path) = session.model.span_path_of(item).map(str::to_owned) else {
            return false;
        };
        let spans = session.state.view == ViewMode::Spans;
        let filter = session.state.filter.clone();
        drop(session);

        if !spans {
            self.session().handle_input("view spans", self);
        }
        let window = filter.as_ref().and_then(Predicate::span_window);
        let to = self.span_nav.window_onto(&path, window.clone());
        if to != window {
            let line = window_line(to.as_deref(), filter);
            self.session().handle_input(&line, self);
        }
        self.shown_tree()
            .is_some_and(|tree| self.span_nav.select(&tree, item))
    }

    pub(super) fn handle_event(&mut self, event: Event) {
        match event {
            // Terminals which report key repeats and releases would otherwise
            // type each key more than once.
            // Asked for every key, a terminal sends shift and the locks on
            // their own too: those are held for another key, not pressed, so
            // must not end a cycle or move a tree the way a key does.
            Event::Key(KeyEvent {
                code:
                    KeyCode::Modifier(_) | KeyCode::CapsLock | KeyCode::NumLock | KeyCode::ScrollLock,
                ..
            }) => {}
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            // There is no prompt on the screen to paste into while the user is
            // being asked about a command.
            Event::Paste(text) if !self.shown.borrow().confirm_run => self.prompt.take_paste(&text),
            _ => {}
        }

        if let Some(item) = self.picked.take() {
            self.select_item(item);
        }

        // Commands hand the view its new state through `invalidate`, but the
        // keys handled here change the session without running one -- ctrl-c
        // ends it, esc closes the side bar -- so the state is taken again
        // after every event, through the same one place which reads it.
        let mut session = self.session();
        self.invalidate(session.view_state());
        // And where the history has been walked to, which is the session's as
        // well but is not part of what it hands the view to draw.
        let history = session.history_indicator();
        // Asked once per event, since it is the opening which moves the focus:
        // asking takes the flag, so a side bar left open does not take the
        // focus back from every key after it.
        let opened_sidebar = session.take_sidebar_opened();
        let new_sidebar = session.take_sidebar_new();
        let model_replaced = session.take_model_replaced();
        drop(session);
        self.history = history;
        if model_replaced {
            self.forget_ids();
        }

        // The next side bar is a fresh piece of text, and starts at the top of
        // it -- or the end -- rather than wherever the last one was left,
        // whether that one was closed first or shown over.
        if new_sidebar {
            self.scroll_side.set(None);
        }

        // A panel which has gone cannot keep the focus: the side bar can be
        // closed by the very key aimed at it, and by a command as well. Read
        // after the state is taken, since that is what says the panel has gone.
        if self.shown.borrow().side_bar.is_none() {
            if self.focus == Focus::Side {
                self.focus = Focus::Input;
            }
            self.scroll_side.set(None);
        } else if opened_sidebar {
            // A side bar which has just opened is what the user asked for, so
            // the keys go to it -- the arrows read it rather than the table
            // under it, and esc hands them back to the command input.
            self.focus = Focus::Side;
        }

        self.sync_spans(new_sidebar);
        self.sync_current();
    }

    /// Let go of the ids kept from a model which has been replaced, leaving
    /// the selection on the row it was on: an id is a position in its own
    /// model, and in another is some other event or span.
    ///
    /// What is open in the spans view's tree is kept, since that is by path.
    pub(super) fn forget_ids(&mut self) {
        self.selected.0 = None;
        self.span_nav.forget_selected();
        self.unsquashed.clear();
    }

    /// Hand a side bar which follows the main panel's selection what is
    /// selected now.
    pub(super) fn sync_current(&self) {
        let current = match self.shown_tree() {
            Some(tree) => self.span_nav.current(&tree),
            None => self.selected_event(),
        };
        let mut session = self.session();
        if session.set_sidebar_current(current, self) {
            self.invalidate(session.view_state());
        }
    }

    /// Keep the spans view's tree and a side bar of spans in step while both
    /// are shown: what one collapses, the other does, and the selection moves
    /// in both.
    ///
    /// The one a key went to leads. With no key to either -- a line was run
    /// -- a side bar which has just opened takes the tree's, and otherwise
    /// the tree follows the side bar, which is the one of the two listing
    /// every span.
    fn sync_spans(&mut self, new_sidebar: bool) {
        let moved = self.spans_moved.take();
        let Some(tree) = self.shown_tree() else {
            self.spans_synced = false;
            return;
        };
        let fold = self.session().sidebar_span_fold();
        let Some(fold) = fold else {
            self.spans_synced = false;
            return;
        };
        let joined = !self.spans_synced;
        self.spans_synced = true;
        match moved {
            Some(SpansMoved::Tree) => {}
            Some(SpansMoved::Side) => return self.span_nav.follow(&tree, &fold),
            None if joined && new_sidebar => {}
            None => return self.span_nav.follow(&tree, &fold),
        }
        let fold = self.span_nav.fold(&tree);
        let mut session = self.session();
        session.set_sidebar_span_fold(&fold, self);
        // The side bar's text has changed under what was taken to draw.
        self.invalidate(session.view_state());
    }

    fn handle_key(&mut self, key: KeyEvent) {
        let unsquashed = take(&mut self.unsquashed);
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            // Ending goes through the session rather than straight to a flag
            // here, so that ctrl-c ends the program the same way the `exit`
            // command does, and anything else watching the session -- a
            // session file, another view -- sees the same ending.
            self.session().exit();
            return;
        }

        if self.shown.borrow().confirm_run {
            return self.handle_confirm_key(key);
        }

        // The ring is the panels on the screen, so a key for the side panel
        // while it is closed falls through to the focused panel, which has
        // nothing bound to it.
        if let KeyCode::F(n) = key.code
            && key.modifiers.is_empty()
            && let Some(focus) = Focus::ring(self.shown.borrow().side_bar.is_some())
                .iter()
                .find(|f| f.key() == n)
        {
            self.focus = *focus;
            return;
        }

        // Ctrl and tab move the focus round the screen, which is the one thing
        // besides quitting which is not the focused panel's to handle.
        // Terminals send shift-tab as `BackTab`, so ctrl-shift-tab arrives as
        // `BackTab` with ctrl still on it.
        if key.modifiers.contains(KeyModifiers::CONTROL) {
            match key.code {
                KeyCode::Tab => return self.shift_focus(true),
                KeyCode::BackTab => return self.shift_focus(false),
                _ => {}
            }
        }

        // Shift and the arrows walk the session's history, which the arrows
        // alone used to do: those are the lines already run now, which is what
        // a terminal's arrows do and what the user reaches for far more often.
        // Only from the command input, which is the panel a walk is driven and
        // drawn from -- and only shift on its own, so that a chord with ctrl or
        // alt in it as well is still free for a command bound later.
        if key.modifiers == KeyModifiers::SHIFT && self.focus == Focus::Input {
            match key.code {
                KeyCode::Up => return self.session().history_prev(self),
                KeyCode::Down => return self.session().history_next(self),
                _ => {}
            }
        }

        // Everything else goes to the side bar's controller while its panel has
        // the focus, whatever modifiers are on it. Esc is the exception: it closes the bar, which
        // is what the status bar tells the user it does, so the controller
        // never sees it and cannot keep the user in there.
        if self.focus == Focus::Side && key.code != KeyCode::Esc {
            if let Some(press) = key_press(key) {
                self.spans_moved = Some(SpansMoved::Side);
                self.session().press(press, self);
            }
            return;
        }

        // The spans view has its own use for the arrows alone, so there it is
        // only alt and an arrow which scrolls sideways.
        if self.focus == Focus::Main
            && (key.modifiers == KeyModifiers::ALT
                || key.modifiers.is_empty() && self.shown_tree().is_none())
        {
            let (left, right) = self.x_steps.get();
            match key.code {
                KeyCode::Left => return self.scroll_x = left,
                KeyCode::Right => return self.scroll_x = right,
                _ => {}
            }
        }

        // Modified keys are left alone, to keep them free for commands bound
        // later -- including during a cycle, so that a chord aimed at a command
        // yet to exist does not end one.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return;
        }

        // Esc is the way back out of wherever the user has got to: it closes
        // the side bar, which is what the status bar says it does, and it hands
        // the focus back to the command input from any panel, so that typing a
        // command is always one key away. The command input has a use of its
        // own for it -- giving up on a cycle -- so it is only taken here when
        // the focus is elsewhere.
        if key.code == KeyCode::Esc && self.focus != Focus::Input {
            self.focus = Focus::Input;
            self.session().close();
            return;
        }

        match self.focus {
            Focus::Input => self.handle_prompt_key(key),
            Focus::Main => {
                match key.code {
                    KeyCode::Char('h') => return self.session().handle_input("help", self),
                    KeyCode::Char('`') => {
                        self.focus = Focus::Input;
                        return self.prompt.restart("`");
                    }
                    // The focus stays here, so the arrows keep moving the
                    // selection the side bar follows: the opening is taken
                    // before the view sees it, which typing the line does not
                    // do.
                    KeyCode::Char('f') => {
                        let mut session = self.session();
                        session.handle_input("fields by current", self);
                        session.take_sidebar_opened();
                        return;
                    }
                    KeyCode::Char('d') => return self.session().handle_input("detail", self),
                    KeyCode::Char('s') => return self.toggle_squashed(unsquashed),
                    _ => {}
                }
                if let Some(tree) = self.shown_tree() {
                    self.tree_key(key, &tree)
                } else if let Some(by) = scroll_of(key) {
                    self.step_selected(by)
                }
            }
            // The side panel's keys are its controller's, and are handled
            // above: nothing is left to do with one here.
            Focus::Side => {}
        }
    }
}

/// The two trees of spans a key can move; see [`Tui::sync_spans`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum SpansMoved {
    /// The spans view's, in the main panel.
    Tree,
    /// A side bar of spans.
    Side,
}
#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use ratatui::crossterm::event::ModifierKeyCode;

    use super::*;
    use crate::data::model::Model;
    use crate::input::InputSource;
    use crate::session::{Reloaded, Session};
    use crate::tui::test_utils::*;

    #[test]
    fn only_an_answer_does_anything_while_the_saved_command_is_asked_about() {
        let (mut tui, session) = confirming("true");
        for code in [KeyCode::Char('a'), KeyCode::Enter, KeyCode::Esc] {
            tui.handle_event(press(code));
        }
        tui.handle_event(Event::Paste("y".to_owned()));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('y'),
            KeyModifiers::CONTROL,
        )));
        assert!(session.lock().unwrap().view_state().confirm_run);

        // The answer is taken without enter, and is not typed at the prompt.
        tui.handle_event(press(KeyCode::Char('n')));
        assert!(!tui.shown.borrow().confirm_run);
        assert!(!tui.terminated());
        assert_eq!(tui.prompt.input, "");
        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("Command not run"), "{drawn}");
    }
    #[test]
    fn the_saved_command_is_run_by_y_and_the_program_ended_by_x_or_ctrl_c() {
        let (mut tui, _session) = confirming("true");
        tui.handle_event(press(KeyCode::Char('y')));
        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("Running `true` (pid"), "{drawn}");

        for end in [press(KeyCode::Char('x')), ctrl_c()] {
            let (mut tui, _session) = confirming("true");
            tui.handle_event(end);
            assert!(tui.terminated());
        }
    }
    #[test]
    fn keys_with_nothing_bound_to_them_are_ignored() {
        // `up` is bound only while cycling, and `insert` not at all.
        let tui = typed(&[
            KeyCode::Char('a'),
            KeyCode::Up,
            KeyCode::F(12),
            KeyCode::Insert,
        ]);
        assert_eq!(tui.prompt.input, "a");
        assert!(!tui.terminated());
        assert!(tui.shown.borrow().side_bar.is_none());
    }
    #[test]
    fn enter_submits_the_line_to_the_session() {
        let (mut tui, session) = bound();
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Enter));

        // Cleared before the session sees the line, so a redraw from inside
        // `handle_input` shows the next prompt rather than the line running.
        assert_eq!(tui.prompt.input, "");
        assert_eq!(tui.prompt.cursor, 0);
        // The line ran, and what it did came back through `invalidate`
        // rather than being read from the session afterwards.
        assert!(session.lock().unwrap().has_sidebar());
        assert!(tui.shown.borrow().side_bar.is_some());
    }
    #[test]
    fn enter_and_tab_on_an_empty_prompt_do_nothing() {
        // Both hand the line to the session, which finds no command in it.
        // Neither may take that as an error: this is what the keys do most of
        // the time a user leans on them.
        let (mut tui, session) = bound();
        tui.handle_event(press(KeyCode::Enter));
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("", 0));
        assert!(tui.prompt.cycle.is_none());
        assert!(!session.lock().unwrap().terminated());
    }
    #[test]
    fn a_command_nobody_knows_is_shown_rather_than_run() {
        // The session puts the problem in the status bar, and the view has to
        // be told, or the bar would still be showing the message before it.
        let mut tui = tui();
        type_str(&mut tui, "zzz");
        tui.handle_event(press(KeyCode::Enter));

        let drawn = drawn(&tui, 80, 16);
        assert!(drawn.contains("no command matches `zzz`"), "{drawn}");
    }
    #[test]
    fn tab_asks_the_session_for_completions() {
        // End to end, through the session: `he` names `help` and nothing
        // else, so the prompt takes it, with no cycle to count through.
        let mut tui = tui();
        type_str(&mut tui, "he");
        tui.handle_event(press(KeyCode::Tab));

        // With the space a finished command word is followed by, so the
        // cursor is past it and ready for an argument.
        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("help ", 5));
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> help"), "{drawn}");
        assert!(!drawn.contains("1/2"), "{drawn}");
    }
    #[test]
    fn tab_shows_the_first_of_several_completions_in_the_prompt() {
        // `hi` names both `history` and `highlight`. The candidate on show is
        // what says which one the indicator in the corner is counting, so the
        // prompt has to change as the cycle starts -- a count over the line
        // the user typed says nothing at all.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!(
            (tui.prompt.input.as_str(), tui.prompt.cursor),
            ("highlight ", 10)
        );
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> highlight"), "{drawn}");
        // Second of three: the line as it stands is the first.
        assert!(drawn.contains("1/3"), "{drawn}");
    }
    #[test]
    fn a_placeholder_stands_in_the_prompt_as_selected_text() {
        // End to end: `search` takes free text, which there is nothing to
        // offer a list of, so what the session sends is a placeholder saying
        // what belongs there.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert_eq!(tui.prompt.input, "search <TERM?>");
        // Selected, every character of it: the cursor is hidden while it is
        // shown, rather than sitting on its first character and inverting
        // that one back.
        assert_eq!(selected(&tui, 40, 16), "<TERM?>");
        assert_eq!(cursor(&tui, 40, 16), None);
        let drawn = drawn(&tui, 40, 16);
        assert!(drawn.contains("> search <TERM?>"), "{drawn}");
        // The prompt still knows where what is typed will go, which is in
        // front of the selection rather than after it.
        assert_eq!(tui.prompt.cursor, "search ".len());
    }
    #[test]
    fn a_placeholder_is_not_cycled_through() {
        // There is only the one, so there is nothing to step to and nothing
        // to count: no cycle, and no indicator in the corner.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));

        assert!(tui.prompt.cycle.is_none());
        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains("1/1"), "{drawn}");
        assert!(!drawn.contains("2/2"), "{drawn}");
    }
    #[test]
    fn typing_replaces_the_placeholder() {
        // It is the session's text, not the user's: the first key they press
        // puts their character where it was rather than after it.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        type_str(&mut tui, "db");

        assert_eq!(
            (tui.prompt.input.as_str(), tui.prompt.cursor),
            ("search db", 9)
        );
        assert_eq!(tui.prompt.placeholder, 0);
        assert_eq!(selected(&tui, 40, 16), "");
    }
    #[test]
    fn enter_runs_the_line_without_the_placeholder() {
        // Enter is the user putting nothing in the placeholder's place, so
        // the line which runs is the one they typed -- `search <TERM?>` is not
        // a search for the word `<TERM?>`.
        let (mut tui, _session) = bound();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(press(KeyCode::Enter));

        assert_eq!(tui.prompt.previous, "search ");
        assert_eq!(tui.prompt.input, "");
        assert_eq!(tui.prompt.placeholder, 0);
        // The line ran: a line which had not would have put a caret under it.
        let drawn = drawn(&tui, 40, 16);
        assert!(!drawn.contains('^'), "{drawn}");
    }
    #[test]
    fn esc_closes_the_side_bar() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "the help text");
        type_str(&mut tui, "help");

        tui.handle_event(press(KeyCode::Esc));

        assert!(!session.lock().unwrap().has_sidebar());
        // Closing is all esc does: the line being typed is not the side bar,
        // and is still there to finish.
        assert_eq!((tui.prompt.input.as_str(), tui.prompt.cursor), ("help", 4));
    }
    #[test]
    fn esc_does_not_close_the_side_bar_while_cycling() {
        // Cycling has its own use for esc -- putting back the text a candidate
        // replaced -- and that use comes first, so the side bar stays open.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "the help text");
        type_str(&mut tui, "e");
        tui.prompt
            .complete_with(suggestions(&["e", "exit", "export"]));

        tui.handle_event(press(KeyCode::Esc));

        assert_eq!(tui.prompt.input, "e");
        assert!(session.lock().unwrap().has_sidebar());

        // The cycle is over, so the next esc closes as usual.
        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }
    #[test]
    fn a_modified_key_does_not_end_a_cycle() {
        // Chords are being kept for commands bound later; ending the cycle on
        // one would make those commands change the prompt as a side effect.
        let mut tui = tui();
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('a'),
            KeyModifiers::ALT,
        )));

        assert_eq!(tui.prompt.input, "exit");
        assert!(tui.prompt.cycle.is_some());
    }
    #[test]
    fn a_modifier_pressed_on_its_own_does_not_end_a_cycle() {
        // Every key is asked for as an escape code, so shift arrives alone
        // as the user reaches for the key it is held for.
        let mut tui = tui();
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Modifier(ModifierKeyCode::LeftShift),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.prompt.input, "exit");
        assert!(tui.prompt.cycle.is_some());
    }
    #[test]
    fn ctrl_c_quits() {
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_c());

        assert!(tui.terminated());
        // Through the session rather than by a flag of the tui's own, so that
        // a session held elsewhere sees the same end the user asked for.
        assert!(session.lock().unwrap().terminated());
        // The `c` is not also typed into the command input.
        assert_eq!(tui.prompt.input, "");
    }
    #[test]
    fn an_event_which_does_nothing_does_not_quit() {
        // The terminate check runs after every event, including the ones no key
        // is bound to, so it has to read the session rather than assume.
        let (mut tui, _session) = bound();
        tui.handle_event(press(KeyCode::F(12)));
        tui.handle_event(Event::Resize(10, 10));

        assert!(!tui.terminated());
    }
    #[test]
    fn other_modified_keys_are_left_free_for_later() {
        let mut tui = tui();
        for modifiers in [KeyModifiers::CONTROL, KeyModifiers::ALT] {
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Char('a'), modifiers)));
            tui.handle_event(Event::Key(KeyEvent::new(KeyCode::Enter, modifiers)));
        }

        assert_eq!(tui.prompt.input, "");
        assert!(!tui.terminated());
    }
    #[test]
    fn shifted_characters_are_typed() {
        let mut tui = tui();
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Char('A'),
            KeyModifiers::SHIFT,
        )));

        assert_eq!(tui.prompt.input, "A");
    }
    #[test]
    fn only_key_presses_are_acted_on() {
        let mut tui = tui();
        let mut key = KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE);
        for kind in [KeyEventKind::Release, KeyEventKind::Repeat] {
            key.kind = kind;
            tui.handle_event(Event::Key(key));
        }
        tui.handle_event(Event::Resize(10, 10));
        tui.handle_event(Event::FocusLost);

        assert_eq!(tui.prompt.input, "");
    }
    #[test]
    fn the_command_input_starts_with_the_focus() {
        // It is what everything else is driven from, so a user who has not
        // asked for another panel is typing a command.
        assert_eq!(tui().focus, Focus::Input);
    }
    #[test]
    fn ctrl_tab_moves_the_focus_clockwise_and_back() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        // Clockwise from the command input along the bottom: up to the main
        // panel on the left, across to the side panel on the right, and back
        // down again.
        for expected in [Focus::Main, Focus::Side, Focus::Input, Focus::Main] {
            tui.handle_event(ctrl_tab(true));
            assert_eq!(tui.focus, expected);
        }

        for expected in [Focus::Input, Focus::Side, Focus::Main] {
            tui.handle_event(ctrl_tab(false));
            assert_eq!(tui.focus, expected);
        }
    }
    #[test]
    fn the_function_keys_move_the_focus_to_their_panel() {
        let (mut tui, session) = bound();
        // Ignored rather than focusing a panel which is not on the screen.
        tui.handle_event(press(KeyCode::F(3)));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        for (n, expected) in [(1, Focus::Main), (3, Focus::Side), (2, Focus::Input)] {
            tui.handle_event(press(KeyCode::F(n)));
            assert_eq!(tui.focus, expected);
        }
    }
    #[test]
    fn a_side_bar_which_asks_for_the_focus_is_given_it_as_it_opens() {
        // `history` is a list to walk, so the keys go to it without a ctrl-tab
        // first -- it is what the user just asked for.
        let mut tui = tui();
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));

        assert_eq!(tui.focus, Focus::Side);
    }
    #[test]
    fn a_side_bar_which_does_not_ask_for_the_focus_leaves_it_alone() {
        // `help` is a page read while the next command is typed, and typing it
        // must not need an esc first.
        let mut tui = tui();
        type_str(&mut tui, "help");
        tui.handle_event(press(KeyCode::Enter));

        assert!(tui.shown.borrow().side_bar.is_some());
        assert_eq!(tui.focus, Focus::Input);
    }
    #[test]
    fn a_side_bar_left_open_does_not_take_the_focus_back() {
        // It is the opening which moves the focus, not the side bar being
        // there: once the user has moved the focus off it, the keys after that
        // have to stay where they were put while the side bar is still up.
        let mut tui = tui();
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));
        // Ctrl-tab rather than esc, which would close the side bar as well.
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Input);

        type_str(&mut tui, "x");
        assert_eq!(tui.focus, Focus::Input);
        assert_eq!(tui.prompt.input, "x");
        assert!(tui.shown.borrow().side_bar.is_some());
    }
    #[test]
    fn the_side_panel_takes_the_focus_only_while_it_is_shown() {
        // A hidden panel is one the user cannot see the focus on, so the ring
        // is the two panels which are always there.
        let (mut tui, session) = bound();
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Main);
        tui.handle_event(ctrl_tab(true));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        tui.handle_event(ctrl_tab(false));
        assert_eq!(tui.focus, Focus::Side);
    }
    #[test]
    fn closing_the_side_bar_hands_the_focus_back_to_the_command_input() {
        // The panel the focus was on is no longer drawn, and a command can
        // close it just as the key pressed at it can.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");
        tui.handle_event(ctrl_tab(false));
        assert_eq!(tui.focus, Focus::Side);

        session.lock().unwrap().close();
        tui.handle_event(Event::FocusGained);
        assert!(tui.shown.borrow().side_bar.is_none());
        assert_eq!(tui.focus, Focus::Input);
    }
    #[test]
    fn esc_brings_the_focus_back_to_the_command_input() {
        // Whatever the user has got to, typing a command is one key away --
        // with a side bar to close on the way or without one.
        let (mut tui, session) = bound();
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.focus, Focus::Input);

        show_side_bar(&tui, &session, "help", "text");
        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.focus, Focus::Input);
        assert!(tui.shown.borrow().side_bar.is_none());
    }
    #[test]
    fn tab_walks_the_candidates_once_a_cycle_is_open() {
        // Tab is what opened the cycle, so it is what the user presses again
        // for the next candidate. Taking the one on show and completing that
        // instead would leave the prompt on the first of them whatever they
        // pressed.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "highlight ");

        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "history ");
        // Round through the line as it stands, as the arrows go.
        tui.handle_event(press(KeyCode::Tab));
        assert_eq!(tui.prompt.input, "hi");
        assert!(tui.prompt.cycle.is_some());
    }
    #[test]
    fn shift_tab_walks_the_candidates_backwards() {
        // The other way round the list, for the candidate which has just gone
        // past. Shift is not one of the modifiers which are left alone, so it
        // arrives here as a key of its own.
        let mut tui = tui();
        type_str(&mut tui, "hi");
        tui.handle_event(press(KeyCode::Tab));

        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.prompt.input, "hi");
        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(tui.prompt.input, "history ");
    }
    #[test]
    fn a_pasted_line_replaces_the_placeholder_as_typing_does() {
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(Event::Paste("db".to_owned()));

        assert_eq!(tui.prompt.input, "search db");
    }
    #[test]
    fn a_key_which_types_nothing_still_takes_the_placeholder_away() {
        // The placeholder lasts until the next key, whatever it is: leaving
        // it up while the user moves around the line would leave text in the
        // prompt which is not theirs and is no longer about to be replaced.
        let mut tui = tui();
        type_str(&mut tui, "search");
        tui.handle_event(press(KeyCode::Tab));
        tui.handle_event(press(KeyCode::Left));

        assert_eq!(tui.prompt.input, "search ");
        assert_eq!(tui.prompt.placeholder, 0);
    }
    #[test]
    fn typing_reaches_the_command_input_only_while_it_has_the_focus() {
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "text");

        for focus in [Focus::Main, Focus::Side] {
            tui.focus = focus;
            type_str(&mut tui, "abc");
            tui.handle_event(press(KeyCode::Enter));
            assert_eq!(tui.prompt.input, "", "{focus:?}");
            // Nor did the line which was never typed run.
            assert_eq!(tui.prompt.previous, "", "{focus:?}");
        }

        tui.focus = Focus::Input;
        type_str(&mut tui, "abc");
        assert_eq!(tui.prompt.input, "abc");
    }
    #[test]
    fn the_main_panels_selection_moves_only_while_it_has_the_focus() {
        // The arrows are the command input's own while it has the focus --
        // they step a completion there -- so the panel they move is the one
        // being pointed at.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));

        drawn(&tui, 40, 20);
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::PageDown));
        assert_eq!(selected(&tui, 40, 20).trim_end(), "row0");

        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui, 40, 20).trim_end(), "row1");
    }
    #[test]
    fn the_side_panel_scrolls_while_it_has_the_focus() {
        // Six words at this width are one to a line, and the panel holds four
        // of them.
        let (mut tui, session) = bound();
        show_side_bar(&tui, &session, "help", "one\ntwo\nthree\nfour\nfive\nsix");
        assert_eq!(side_panel(&tui, 40, 18), ["one", "two", "three", "four"]);

        // The arrows are the command input's own while it has the focus, so
        // the panel only moves once it is the one being pointed at.
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");

        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(side_panel(&tui, 40, 18), ["two", "three", "four", "five"]);
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(side_panel(&tui, 40, 18)[0], "one");
    }
    #[test]
    fn every_key_but_the_ones_the_tui_keeps_reaches_the_side_bar() {
        // The side bar is handed the keys so that it can do its own things
        // with them, not just scroll; the two it never sees are the two the
        // user could not get out of the panel without.
        let (mut tui, session) = bound();
        let keys = show_side_bar(&tui, &session, "help", "one\ntwo");
        tui.focus = Focus::Side;

        tui.handle_event(press(KeyCode::Char('x')));
        tui.handle_event(press(KeyCode::Enter));
        assert_eq!(*keys.lock().unwrap(), [Key::Char('x'), Key::Enter]);

        // Shift and the arrows walk the session's history from the command
        // input, but here they are the arrows.
        tui.handle_event(shift_arrow(true));
        assert_eq!(keys.lock().unwrap().last(), Some(&Key::Up));

        // Esc closes the bar rather than reaching it, and ctrl-tab moves the
        // focus on, so neither is added to the list.
        tui.handle_event(Event::Key(KeyEvent::new(
            KeyCode::Tab,
            KeyModifiers::CONTROL,
        )));
        assert_eq!(tui.focus, Focus::Input);
        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
        assert_eq!(keys.lock().unwrap().len(), 3);
    }
    #[test]
    fn the_prompt_keeps_the_line_as_it_was_typed_whatever_the_history_keeps() {
        // Two lists of lines, and only one of them is tidied: the session's
        // frames say what it did, while the prompt's are the lines the user
        // typed, which up and down walk back through as a terminal's do.
        let mut tui = tui();
        run_lines(&mut tui, &["se   warn", "so time"]);

        assert_eq!(tui.prompt.history, ["se   warn", "so time"]);
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "so time");

        // The frames the session kept are the tidied ones, which is what a
        // walk through them shows above the prompt.
        tui.handle_event(press(KeyCode::Esc));
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, ..)| l.as_str()),
            Some("search warn")
        );
    }
    #[test]
    fn shift_and_an_arrow_reaches_the_history_side_bar_as_the_arrow_does() {
        // Shift and the arrows walk the history from the command input; with
        // the side bar in front of the user they have to keep working there.
        let mut tui = tui();
        type_str(&mut tui, "search one");
        tui.handle_event(press(KeyCode::Enter));
        type_str(&mut tui, "history");
        tui.handle_event(press(KeyCode::Enter));

        tui.handle_event(shift_arrow(true));
        assert_eq!(selected(&tui, 100, 20), "   1");
        tui.handle_event(shift_arrow(false));
        assert_eq!(selected(&tui, 100, 20), "   0");
    }
    #[test]
    fn esc_closes_the_side_bar_from_whichever_panel_has_the_focus() {
        // The status bar says `<esc> to hide side bar` without saying where to
        // stand to press it.
        for focus in [Focus::Input, Focus::Main, Focus::Side] {
            let (mut tui, session) = bound();
            show_side_bar(&tui, &session, "help", "text");
            tui.focus = focus;

            tui.handle_event(press(KeyCode::Esc));
            assert!(!session.lock().unwrap().has_sidebar(), "{focus:?}");
            assert_eq!(tui.focus, Focus::Input, "{focus:?}");
        }
    }
    #[test]
    fn the_arrows_walk_the_spans_view_while_the_main_panel_has_the_focus() {
        let model = Model::from_lines(span_lines(&[&["a", "b", "c", "d"], &["x"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        // The tree's cell of the selected row: the row is selected whole.
        let selected = |tui: &Tui| {
            let row = selected(tui, 60, 20);
            row.trim().split("  ").next().unwrap().to_owned()
        };
        let window = || {
            let session = session.lock().unwrap();
            session.state.filter.as_ref().and_then(|f| f.span_window())
        };

        drawn(&tui, 60, 20);
        assert_eq!(selected(&tui), "a ▾");
        tui.focus = Focus::Input;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui), "a ▾", "the prompt has the focus");

        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(selected(&tui), "└─ c ▸");
        // Opening the deepest level moves the window down a level, in the
        // filter: straight away, since `c` has no events of its own to show
        // where it is.
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(window().as_deref(), Some("a.0"));
        let panel = main_panel(&tui, 60, 20);
        assert!(panel[1].starts_with("b "), "{panel:?}");
        assert_eq!(selected(&tui), "└─ c ▾");

        // And back up: `b` is open, so it closes first.
        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Left));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(window(), None);
        assert!(main_panel(&tui, 60, 20)[1].starts_with("a "));
    }
    #[test]
    fn tab_and_shift_tab_open_every_span_with_the_selected_one_s_name() {
        // Terminals send shift-tab as `BackTab`, so that is what has to
        // reach the tree, and not be taken as moving the focus.
        let model = Model::from_lines(span_lines(&[&["a", "b"], &["x", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Tab));
        let panel = main_panel(&tui, 60, 30);
        assert_eq!(panel[2], "└─ b (1)    07:04:38.000000");
        assert_eq!(panel[5], "x ▾         07:04:38.000001");
        assert_eq!(panel[6], "└─ b (1)    07:04:38.000001");
        tui.handle_event(press(KeyCode::BackTab));
        assert_eq!(main_panel(&tui, 60, 30)[4], "└─ b (1) ▸  07:04:38.000001");
        assert_eq!(tui.focus, Focus::Main);
    }
    #[test]
    fn f_in_the_spans_view_lists_the_fields_of_the_selected_span() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"a","id":1}]}"#,
        ]);
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Char('f')));
        assert_eq!(session.lock().unwrap().sidebar_text(), "a\n   id");
        assert_eq!(tui.focus, Focus::Main);
        // Typed, the line moves the focus to the side bar as any list does.
        run_lines(&mut tui, &["fields by current"]);
        assert_eq!(tui.focus, Focus::Side);
    }
    #[test]
    fn f_lists_the_fields_of_the_selected_event_in_the_events_and_grouped_views() {
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m","x":1}}"#,
            r#"{"level":"INFO","fields":{"message":"n","y":1}}"#,
        ]);
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        let text = || session.lock().unwrap().sidebar_text();
        for line in ["view events", "group level"] {
            run_lines(&mut tui, &[line]);
            tui.focus = Focus::Main;
            tui.handle_event(press(KeyCode::Home));
            tui.handle_event(press(KeyCode::Char('f')));
            assert_eq!(tui.focus, Focus::Main);
            assert!(text().contains('x'), "{line}: {}", text());
            // And follows the selection as it moves.
            tui.handle_event(press(KeyCode::Down));
            assert!(text().contains('y'), "{line}: {}", text());
            assert!(!text().contains('x'), "{line}: {}", text());
        }
    }
    /// A [`Tui`] with `lines` run over an event `m0`, `m1` and so on in each
    /// of `paths` of spans.
    fn over_spans(paths: &[&[&str]], lines: &[&str]) -> Tui {
        let events = span_lines(paths)
            .into_iter()
            .enumerate()
            .map(|(i, line)| line.replace(r#""m""#, &format!(r#""m{i}""#)));
        let model = Model::from_lines(events);
        let session = Session::new(InputSource::None, model, None);
        let mut tui = Tui::new(Arc::new(Mutex::new(session)));
        run_lines(&mut tui, lines);
        tui
    }
    /// Press `key` on the line of the side bar ending in `name`.
    fn press_on_side(tui: &mut Tui, name: &str, key: KeyCode) {
        tui.focus = Focus::Side;
        tui.handle_event(press(KeyCode::Home));
        let text = tui.session().sidebar_text();
        let line = text.lines().position(|l| l.ends_with(name)).unwrap();
        while tui.sidebar_selection.borrow().as_ref().unwrap().line != line {
            tui.handle_event(press(KeyCode::Down));
        }
        tui.handle_event(press(key));
    }
    /// The text of the main panel's selected row.
    fn main_selected(tui: &mut Tui) -> String {
        tui.session().close();
        tui.invalidate(tui.session().view_state());
        selected(tui, 100, 30)
    }
    const NESTED: &[&[&str]] = &[&["a"], &["a", "b"], &["a", "b", "c", "d", "e"], &["x"]];

    #[test]
    fn d_shows_the_detail_of_the_selection_and_follows_it() {
        let mut tui = over_spans(NESTED, &["view events"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Char('d')));
        assert_eq!(tui.focus, Focus::Side);
        let first = |tui: &Tui| {
            tui.session()
                .sidebar_text()
                .lines()
                .next()
                .map(str::to_owned)
        };
        assert_eq!(first(&tui).unwrap(), "message:        m0");

        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(first(&tui).unwrap(), "message:        m1");
    }
    #[test]
    fn an_event_picked_in_the_detail_is_selected_and_the_detail_stays() {
        let mut tui = over_spans(NESTED, &["view spans", "detail"]);
        let before = tui.session().sidebar_text();
        assert!(before.contains("span:           a"), "{before}");
        press_on_side(&mut tui, "m1", KeyCode::Enter);
        assert_eq!(tui.session().sidebar_text(), before);
        assert_eq!(tui.focus, Focus::Side);
        // Moving in the main panel is followed again.
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Home));
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Down));
        let text = tui.session().sidebar_text();
        assert!(text.contains("span:           b"), "{text}");
    }
    #[test]
    fn filtering_by_a_value_in_the_detail_keeps_the_event_selected() {
        // Which is no longer the second row of its span.
        let mut tui = over_spans(&[&["x"], &["a"], &["a"]], &["view spans", "detail"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        press_on_side(&mut tui, "m2", KeyCode::Char('d'));
        press_on_side(&mut tui, "  m2", KeyCode::Enter);
        assert_eq!(tui.session().state.filter_text(), r#"message == "m2""#);
        assert!(tui.session().sidebar_text().contains("message:        m2"));
        let row = main_selected(&mut tui);
        assert!(row.contains("m2"), "{row}");
    }
    #[test]
    fn d_in_the_detail_selects_what_it_shows() {
        let mut tui = over_spans(NESTED, &["view spans", "detail"]);
        press_on_side(&mut tui, "m1", KeyCode::Char('d'));
        assert!(tui.session().sidebar_text().contains("message:        m1"));
        assert_eq!(tui.focus, Focus::Side);
        let row = main_selected(&mut tui);
        assert!(row.contains("m1"), "{row}");
    }
    #[test]
    fn a_span_shown_from_the_events_view_is_selected_in_the_spans_view() {
        let mut tui = over_spans(NESTED, &["view events"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Char('d')));
        press_on_side(&mut tui, "  b", KeyCode::Char('d'));
        assert_eq!(tui.session().state.view, ViewMode::Spans);
        assert!(tui.session().sidebar_text().contains("─ m1"));
        let row = main_selected(&mut tui);
        assert!(row.starts_with("└─ b"), "{row}");
    }
    #[test]
    fn the_window_moves_for_a_pick_outside_the_levels_on_show() {
        let mut tui = over_spans(NESTED, &["view spans", "detail"]);
        press_on_side(&mut tui, "─ e", KeyCode::Enter);
        let filter = |tui: &Tui| tui.session().state.filter_text();
        assert_eq!(filter(&tui), r#"span >>> "a.0 |> b.0""#);
        let tree = tui.shown_tree().unwrap();
        let e = tui.span_nav.current(&tree);

        // Already on show, so the window stays.
        press_on_side(&mut tui, "─ d", KeyCode::Enter);
        assert_eq!(filter(&tui), r#"span >>> "a.0 |> b.0""#);
        assert_ne!(tui.span_nav.current(&tui.shown_tree().unwrap()), e);

        // Outside it, and back on show with no window at all.
        press_on_side(&mut tui, "m0", KeyCode::Enter);
        assert_eq!(filter(&tui), "");
        let row = main_selected(&mut tui);
        assert!(row.contains("m0"), "{row}");
    }
    #[test]
    fn an_event_folded_into_a_squashed_row_selects_the_row() {
        let model = Model::from_lines(span_lines(&[&["a"], &["a"], &["a"]]));
        let session = Session::new(InputSource::None, model, None);
        let mut tui = Tui::new(Arc::new(Mutex::new(session)));
        run_lines(&mut tui, &["view spans", "squash", "detail"]);
        // The last of the three.
        press_on_side(&mut tui, "└─ m", KeyCode::Enter);
        let row = main_selected(&mut tui);
        assert!(row.contains("[3]"), "{row}");
    }
    #[test]
    fn a_pick_the_filter_leaves_out_is_said_and_shown_all_the_same() {
        let mut tui = over_spans(NESTED, &["view spans", "filter message == m0", "detail"]);
        press_on_side(&mut tui, "m1", KeyCode::Char('d'));
        assert!(tui.session().sidebar_text().contains("message:        m1"));
        let drawn = drawn(&tui, 100, 30);
        assert!(drawn.contains("Not shown in the main panel"), "{drawn}");
    }
    #[test]
    fn the_selected_event_s_fields_are_let_go_of_with_the_files_it_was_in() {
        let dir = crate::TempDir::new();
        let file = dir.write(
            "a.log",
            concat!(
                r#"{"level":"INFO","fields":{"message":"m","x":1},"spans":[{"name":"a"}]}"#,
                "\n"
            ),
        );
        let mut tui = tui();
        run_lines(
            &mut tui,
            &[&format!("open '{}'", file.display()), "view spans"],
        );
        tui.focus = Focus::Main;
        for key in [KeyCode::Right, KeyCode::Down, KeyCode::Char('f')] {
            tui.handle_event(press(key));
        }
        let text = |tui: &Tui| tui.session().sidebar_text();
        assert!(text(&tui).contains("x"), "{}", text(&tui));

        // The event's id is one the empty model does not hold.
        run_lines(&mut tui, &["close all"]);
        assert!(text(&tui).starts_with("Nothing selected"), "{}", text(&tui));
    }
    #[test]
    fn a_new_model_leaves_the_selection_on_its_row_rather_than_its_id() {
        // The ids count events and spans in the order they were read, so the
        // same lines read the other way round give each to something else.
        let lines = span_lines(&[&["a"], &["b"], &["c"], &["d"]]);
        let model = || Model::from_lines(&lines);
        let reversed = || Model::from_lines(lines.iter().rev());

        for view in ["view events", "view spans"] {
            let session = Session::new(InputSource::None, model(), None);
            let mut tui = Tui::new(Arc::new(Mutex::new(session)));
            run_lines(&mut tui, &[view]);
            press_after_drawing(&mut tui, KeyCode::Down);
            let row = selected(&tui, 80, 20);
            assert!(row.contains("07:04:38.000001"), "{row}");

            // A reread, which wakes the view.
            let reread = Reloaded::Whole(reversed());
            tui.session().input_changed(reread, Vec::new());
            tui.catch_up();
            assert_eq!(selected(&tui, 80, 20), row, "`{view}`, woken");

            // And one a key is handled before the wake is seen, or a line
            // which switches the input.
            press_after_drawing(&mut tui, KeyCode::Home);
            press_after_drawing(&mut tui, KeyCode::Down);
            let reread = Reloaded::Whole(model());
            tui.session().input_changed(reread, Vec::new());
            tui.handle_event(press(KeyCode::Null));
            assert_eq!(selected(&tui, 80, 20), row, "`{view}`, after a key");
        }
    }
    #[test]
    fn a_side_bar_lists_what_has_been_read_since_it_opened() {
        let mut tui = tui();
        run_lines(&mut tui, &["navigate targets"]);
        tui.session()
            .model
            .extend([serde_json::from_str::<crate::data::json::Event>(
                r#"{"level":"INFO","fields":{},"target":"late"}"#,
            )
            .unwrap()]);
        tui.catch_up();
        let shown = tui.shown.borrow();
        assert!(shown.side_bar.as_ref().unwrap().text.contains("late"));
    }
    #[test]
    fn h_in_the_main_panel_opens_the_help() {
        let (mut tui, session) = bound();
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Char('h')));
        assert!(session.lock().unwrap().sidebar_text().contains("`help`"));
    }
    #[test]
    fn backtick_in_the_main_panel_starts_a_fresh_line_with_it() {
        let mut tui = tui();
        run_lines(&mut tui, &["filter a"]);
        type_str(&mut tui, "sea");
        tui.handle_event(press(KeyCode::Tab));
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Char('`')));
        assert_eq!(tui.focus, Focus::Input);
        assert_eq!(tui.prompt.input, "`");
        assert_eq!(tui.prompt.cursor, 1);
        // Whatever was half done in the prompt is given up, but not the lines
        // already run.
        assert!(tui.prompt.cycle.is_none());
        assert_eq!(tui.prompt.placeholder, 0);
        assert_eq!(tui.prompt.history, ["filter a"]);
    }
    /// A tui in the squashed spans view of `paths`, its main panel focused.
    fn squashed_spans(paths: &[&[&str]]) -> (Tui, Arc<Mutex<Session>>) {
        let model = Model::from_lines(span_lines(paths));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans", "squash"]);
        tui.focus = Focus::Main;
        (tui, session)
    }
    #[test]
    fn s_unsquashes_the_selected_span_and_again_squashes_it() {
        let (mut tui, session) = squashed_spans(&[&["request-1"], &["request-2"]]);
        let tops = |tui: &Tui| tui.shown_tree().unwrap().root.children.len();
        assert_eq!(tops(&tui), 1);
        let frames = session.lock().unwrap().history().frames().len();

        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(tops(&tui), 2);
        // A key, not a line: nothing to walk back through.
        assert_eq!(session.lock().unwrap().history().frames().len(), frames);
        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(tops(&tui), 1);
    }
    #[test]
    fn s_unsquashes_spans_squashed_within_each_span_and_again_together() {
        // The first two jobs are squashed under `request-1` before both are
        // squashed with the third under the squashed requests: un-squashing
        // has to undo both passes.
        let (mut tui, _) = squashed_spans(&[
            &["request-1", "job-number-1"],
            &["request-1", "job-number-2"],
            &["request-2", "job-number-3"],
        ]);
        let jobs = |tui: &Tui| tui.shown_tree().unwrap().root.children[0].children.len();
        assert_eq!(jobs(&tui), 1);
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(jobs(&tui), 3);
    }
    #[test]
    fn s_after_another_key_leaves_the_unsquashed_span_alone() {
        let (mut tui, _) = squashed_spans(&[&["request-1"], &["request-2"]]);
        tui.handle_event(press(KeyCode::Char('s')));
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(tui.shown_tree().unwrap().root.children.len(), 2);
    }
    #[test]
    fn s_unsquashes_the_selected_event() {
        let (mut tui, _) = squashed_spans(&[&["a"], &["a"]]);
        tui.handle_event(press(KeyCode::Right));
        tui.handle_event(press(KeyCode::Down));
        let rows = |tui: &Tui| tui.shown_tree().unwrap().root.children[0].events.rows.len();
        assert_eq!(rows(&tui), 1);
        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(rows(&tui), 2);
        tui.handle_event(press(KeyCode::Char('s')));
        assert_eq!(rows(&tui), 1);
    }
    #[test]
    fn s_unsquashes_the_selected_row_of_the_events_and_grouped_views() {
        // The second row is squashed and the first is not.
        let event = |message| format!(r#"{{"level":"INFO","fields":{{"message":"{message}"}}}}"#);
        let model = Model::from_lines(["x", "m", "m"].map(event));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view events", "squash"]);

        for line in ["view events", "group level"] {
            run_lines(&mut tui, &[line]);
            tui.focus = Focus::Main;
            tui.handle_event(press(KeyCode::Home));
            let label = |n: usize| format!(" of {n} ");
            assert!(drawn(&tui, 40, 20).contains(&label(2)), "{line}");
            tui.handle_event(press(KeyCode::Char('s')));
            assert!(drawn(&tui, 40, 20).contains(&label(2)), "{line}");
            assert!(session.lock().unwrap().state.squash.unsquashed.is_empty());

            tui.handle_event(press(KeyCode::Down));
            tui.handle_event(press(KeyCode::Char('s')));
            assert!(drawn(&tui, 40, 20).contains(&label(3)), "{line}");
            tui.handle_event(press(KeyCode::Char('s')));
            assert!(drawn(&tui, 40, 20).contains(&label(2)), "{line}");
        }
    }
    #[test]
    fn s_on_a_span_which_is_not_squashed_does_nothing() {
        let (mut tui, session) = squashed_spans(&[&["a"], &["b"]]);
        tui.handle_event(press(KeyCode::Char('s')));
        assert!(session.lock().unwrap().state.squash.unsquashed.is_empty());
    }
    #[test]
    fn right_opens_a_span_to_its_events_under_its_row() {
        let model = Model::from_lines(span_lines(&[&["a"], &["a", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        tui.focus = Focus::Main;

        // Space and enter are not right: they are left free for something
        // else to be bound to.
        let before = main_panel(&tui, 60, 20);
        tui.handle_event(press(KeyCode::Char(' ')));
        tui.handle_event(press(KeyCode::Enter));
        assert_eq!(main_panel(&tui, 60, 20), before);

        // The event's row is drawn as in the events view, under no heading
        // of its own, with the tree carried on down beside it to `b`.
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..5],
            [
                "a (1)       07:04:38.000000-000001",
                "│           07:04:38.000000         m        info",
                "│",
                "└─ b (1) ▸  07:04:38.000001",
            ]
        );

        tui.handle_event(press(KeyCode::Right));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..3],
            ["a (1) ▸     07:04:38.000000-000001", ""]
        );

        // With shift, `b` goes the same way as `a`: round to its events.
        let shifted = |code| Event::Key(KeyEvent::new(code, KeyModifiers::SHIFT));
        tui.handle_event(shifted(KeyCode::Right));
        tui.handle_event(shifted(KeyCode::Right));
        let panel = main_panel(&tui, 60, 20);
        assert_eq!(panel[4], "└─ b (1)    07:04:38.000001");
        assert_eq!(
            panel[5],
            "            07:04:38.000001         m        info"
        );

        // Left is the same steps backwards.
        tui.handle_event(shifted(KeyCode::Left));
        assert_eq!(
            main_panel(&tui, 60, 20)[1..4],
            [
                "a (1) ▾     07:04:38.000000-000001",
                "└─ b (1) ▸  07:04:38.000001",
                "",
            ]
        );
        tui.handle_event(shifted(KeyCode::Right));
        assert_eq!(main_panel(&tui, 60, 20), panel);
        tui.handle_event(press(KeyCode::Left));
        tui.handle_event(press(KeyCode::Right));
        assert_eq!(main_panel(&tui, 60, 20), panel);
    }
    #[test]
    fn the_spans_view_and_a_side_bar_of_spans_move_together() {
        let model = Model::from_lines(span_lines(&[&["a", "b", "c"], &["x", "y"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans"]);
        let tree_fold = |tui: &Tui| tui.span_nav.fold(&tui.shown_tree().unwrap());
        let side_fold = || session.lock().unwrap().sidebar_span_fold().unwrap();

        // Something collapsed in the tree before the side bar opens: the
        // side bar opens on the tree's, rather than the tree losing it.
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Left));
        tui.focus = Focus::Input;
        run_lines(&mut tui, &["navigate spans"]);
        assert_eq!(tui.focus, Focus::Side);
        assert_eq!(side_fold(), tree_fold(&tui));
        assert_eq!(side_fold().selected.as_deref(), Some("a.0 |> b.0"));
        assert!(
            side_panel(&tui, 60, 20)
                .iter()
                .any(|l| l.trim() == "└─ b ▸")
        );

        // The side bar's keys move the tree.
        tui.handle_event(press(KeyCode::Right));
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(
            tree_fold(&tui).selected.as_deref(),
            Some("a.0 |> b.0 |> c.0")
        );
        tui.handle_event(press(KeyCode::Down));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(tree_fold(&tui), side_fold());
        assert_eq!(tree_fold(&tui).selected.as_deref(), Some("x.0"));

        // And the tree's move the side bar.
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Left));
        assert_eq!(side_fold(), tree_fold(&tui));
        assert_eq!(side_fold().selected.as_deref(), Some("a.0 |> b.0 |> c.0"));
        assert!(side_fold().collapsed.contains("x.0"));
    }
    #[test]
    fn a_side_bar_of_anything_but_spans_is_left_alone_by_the_spans_view() {
        let model = Model::from_lines(span_lines(&[&["a", "b"]]));
        let session = Arc::new(Mutex::new(Session::new(InputSource::None, model, None)));
        let mut tui = Tui::new(Arc::clone(&session));
        run_lines(&mut tui, &["view spans", "navigate targets"]);
        tui.focus = Focus::Main;
        tui.handle_event(press(KeyCode::Left));
        assert!(!tui.spans_synced);
        assert_eq!(session.lock().unwrap().sidebar_span_fold(), None);
    }
    #[test]
    fn the_arrows_walk_the_candidates_rather_than_the_rows_while_cycling() {
        // Up and down step the cycle in the command input, which is where the
        // focus is while one is open, so the rows stay where they are.
        let (mut tui, session) = bound();
        show_content(&tui, &session, numbered(20));
        tui.prompt
            .complete_with(suggestions(&["", "exit", "export"]));

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "export");
        assert_eq!(selected(&tui, 40, 20).trim_end(), "row0");
    }
    #[test]
    fn shift_up_and_down_walk_the_history_while_the_command_input_has_the_focus() {
        // Shift-up is a step back into the frames already run, so the first press
        // lands on the last of them rather than the one before it: nothing has
        // been walked to yet for it to step back from.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("sort time", 2, 2))
        );
        // Back at the oldest frame, which is where the session started: no
        // line reached it, so there is none to show beside it.
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("", 1, 2))
        );
        tui.handle_event(shift_arrow(false));
        assert_eq!(
            tui.history.as_ref().map(|(l, n, m)| (l.as_str(), *n, *m)),
            Some(("sort time", 2, 2))
        );
    }
    #[test]
    fn the_frame_walked_to_is_drawn_above_the_prompt_with_how_far_it_is_through() {
        // In place of the line last run, which is the same part of the panel:
        // what the screen is showing is the frame, so the line which asked for
        // it is the one to have in view.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            "> search foo                        "
        );

        tui.handle_event(shift_arrow(true));
        // The indicator is against the right edge of the frame's own row.
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            "> sort time                      2/2"
        );
        // The oldest frame has no line which reached it, and the row is still
        // drawn: it is where the indicator says which frame is on the screen.
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            input_panel(&tui, 40, 16)[0],
            ">                                1/2"
        );
    }
    #[test]
    fn walking_the_history_leaves_the_line_being_typed_alone() {
        // The history is not the prompt's: a user who walks back to look at
        // what a command did must find the half-typed line still there.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);
        type_str(&mut tui, "sea");

        tui.handle_event(shift_arrow(true));
        assert_eq!(tui.prompt.input, "sea");
        assert_eq!(tui.prompt.cursor, 3);
        assert_eq!(input_panel(&tui, 40, 16)[1].trim_end(), "> sea");

        // And typing does not end the walk of the frames, which nothing the
        // user types reaches: the frame stays on the screen until a line runs.
        type_str(&mut tui, "rch");
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((1, 1)));
    }
    #[test]
    fn down_past_the_last_frame_leaves_the_history() {
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);

        tui.handle_event(shift_arrow(true));
        assert!(tui.history.is_some());
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history, None);
        // And the line last run is back above the prompt.
        assert_eq!(input_panel(&tui, 40, 16)[0].trim_end(), "> sort time");
    }
    #[test]
    fn ctrl_and_the_arrows_are_free_again() {
        // The history moved to shift, so ctrl and an arrow is a chord with
        // nothing bound to it: it walks neither the frames nor the lines.
        let (mut tui, _session) = bound();
        run_lines(&mut tui, &["sort time", "sort level"]);

        for up in [true, false] {
            let code = if up { KeyCode::Up } else { KeyCode::Down };
            tui.handle_event(Event::Key(KeyEvent::new(code, KeyModifiers::CONTROL)));
        }

        assert_eq!(tui.history, None);
        assert_eq!(tui.prompt.input, "");
    }
    #[test]
    fn shift_up_at_the_first_frame_stays_on_it() {
        // Keeping no debt at the top: pressing up there must not have to be
        // undone by as many presses of down before anything moves.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        for _ in 0..5 {
            tui.handle_event(shift_arrow(true));
        }
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((1, 2)));
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((2, 2)));
    }
    #[test]
    fn shift_up_with_nothing_run_yet_does_nothing() {
        let mut tui = tui();
        tui.handle_event(shift_arrow(true));
        tui.handle_event(shift_arrow(false));
        assert_eq!(tui.history, None);
    }
    #[test]
    fn esc_leaves_the_history_before_it_closes_the_side_bar() {
        // Two things answer to esc in the command input, and the walk is the
        // one the user is in the middle of; the side bar is still one more
        // press away.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time"]);
        show_side_bar(&tui, &session, "help", "text");

        tui.handle_event(shift_arrow(true));
        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.history, None);
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }
    #[test]
    fn running_a_line_ends_the_walk() {
        // The line the user has just run is the one the panel has to show,
        // and it goes on the end of the history rather than into the middle
        // of where they had walked to.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);
        tui.handle_event(shift_arrow(true));
        tui.handle_event(shift_arrow(true));

        run_lines(&mut tui, &["sort level"]);
        assert_eq!(tui.history, None);
        assert_eq!(input_panel(&tui, 40, 16)[0].trim_end(), "> sort level");
    }
    #[test]
    fn a_cycle_takes_the_arrows_before_the_recall_does() {
        // Tab opens a list to step through with the same keys, and it is the
        // nearest of the three: the user is looking at the candidates.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time"]);
        tui.prompt
            .complete_with(suggestions(&["s", "search ", "sort "]));

        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "sort ");
        assert_eq!(tui.prompt.recall, None);
    }
    #[test]
    fn the_arrows_walk_the_lines_already_run() {
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo"]);

        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "search foo");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");
        tui.handle_event(press(KeyCode::Down));
        assert_eq!(tui.prompt.input, "search foo");
        // And the session's history was never touched by any of it.
        assert_eq!(tui.history, None);
    }
    #[test]
    fn a_line_which_did_not_run_is_walked_to_as_well() {
        // The session keeps the frames commands made, so a line which named no
        // command left nothing there -- and that is the line a user most wants
        // back, to fix rather than type again.
        let mut tui = tui();
        run_lines(&mut tui, &["zzz", "sort time"]);
        assert_eq!(tui.prompt.history, ["zzz", "sort time"]);

        tui.handle_event(press(KeyCode::Up));
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "zzz");
    }
    #[test]
    fn the_arrows_reach_the_command_input_only_while_it_has_the_focus() {
        // They scroll whichever panel is being pointed at, as they always did.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time"]);
        show_side_bar(&tui, &session, "help", "text");

        for focus in [Focus::Main, Focus::Side] {
            tui.focus = focus;
            tui.handle_event(press(KeyCode::Up));
            assert_eq!(tui.prompt.input, "", "{focus:?}");
        }
    }
    #[test]
    fn the_arrows_start_at_the_frame_the_session_history_has_reached() {
        // Ctrl-up put that frame on the screen, so the line which ran it is
        // where the user is: the arrows carry on from there rather than from
        // the end of the list.
        let mut tui = tui();
        run_lines(&mut tui, &["sort time", "search foo", "sort level"]);
        tui.handle_event(shift_arrow(true));
        assert_eq!(
            tui.history.as_ref().map(|(l, ..)| l.as_str()),
            Some("search foo")
        );

        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "search foo");
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");
        // The frame is still the one on the screen: walking the lines is not
        // walking the frames.
        assert_eq!(tui.history.as_ref().map(|(_, n, m)| (*n, *m)), Some((3, 3)));
    }
    #[test]
    fn esc_unwinds_the_walk_then_the_frames_then_the_side_bar() {
        // Three things answer to esc in the command input, and each press
        // takes the nearest of them: the line the user is looking at, the
        // frame on the screen, and then the panel beside it.
        let (mut tui, session) = bound();
        run_lines(&mut tui, &["sort time", "search foo"]);
        show_side_bar(&tui, &session, "help", "text");
        type_str(&mut tui, "so");
        tui.handle_event(shift_arrow(true));
        tui.handle_event(press(KeyCode::Up));
        assert_eq!(tui.prompt.input, "sort time");

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.prompt.input, "so");
        assert!(tui.history.is_some());
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert_eq!(tui.history, None);
        assert!(session.lock().unwrap().has_sidebar());

        tui.handle_event(press(KeyCode::Esc));
        assert!(!session.lock().unwrap().has_sidebar());
    }
}
