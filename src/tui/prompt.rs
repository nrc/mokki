//! The command input: the line being typed, and everything which types,
//! edits, completes or runs it.
//!
//! Split from the rest of the TUI because it is the one panel with state of
//! its own -- a cursor, a completion cycle, a placeholder -- and because
//! nothing but running a line needs the session, so the editing can be tested
//! on its own.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::cmd::{canonical_line, parse::byte_offset};
use crate::session::Completion;
use crate::tui::screen::{panel_block, panel_title};
use crate::tui::wrap::wrap;

/// The prompt drawn at the start of the command input.
const PROMPT: &str = "> ";

/// What a keystroke needs the session for; see [`Prompt::handle_key`].
///
/// The prompt has done its own part by the time one of these comes back: the
/// line of a `Submit` is already out of the prompt, and the line of a
/// `Complete` is the one to ask about.
pub(super) enum Action {
    /// Run this line.
    Submit(String),
    /// Ask what this line could become, and hand the answer to
    /// [`Prompt::complete_with`].
    Complete(String),
    /// Nothing here wanted the key: esc, which leaves the session's history or
    /// closes the side bar.
    Close,
    /// Walk one line back through the lines already run; see
    /// [`Prompt::recall_prev`]. The caller supplies the anchor, which is the
    /// session's to know.
    RecallPrev,
    /// Walk one line forward through them; see [`Prompt::recall_next`].
    RecallNext,
}

/// The command input's state.
#[derive(Debug, Default)]
pub(super) struct Prompt {
    /// The text typed into the command input, without the [`PROMPT`].
    pub(super) input: String,
    /// Where in `input` the next character goes, as a byte index.
    ///
    /// A byte index rather than a character count so that inserting and
    /// deleting are `String` operations; it is always on a character boundary,
    /// which is what every move through it is careful to keep.
    pub(super) cursor: usize,
    /// How many columns of `input` are scrolled off the left of the panel, as
    /// the last frame left it; see [`Prompt::scroll_to_cursor`].
    scroll: Cell<u16>,
    /// The line last handed to the session, drawn above the prompt so that
    /// what the screen shows has the line which asked for it in view. Empty
    /// until something has been run.
    pub(super) previous: String,
    /// The completion being cycled through, while one is; see [`Cycle`].
    pub(super) cycle: Option<Cycle>,
    /// How many characters at the end of the prompt are a placeholder --
    /// text the session put there to say what belongs in that spot, such as
    /// `<TERM?>` -- rather than anything the user typed. Zero when there is
    /// none.
    ///
    /// It is drawn as selected text and dropped by the next keystroke, so
    /// what it says never reaches the line which runs.
    pub(super) placeholder: usize,
    /// Whether the space at the end of the prompt was put there by a
    /// completion rather than typed.
    ///
    /// A completion which finishes a word leaves a space after it, ready for
    /// what comes next. If what comes next is a space of the user's own, or
    /// the punctuation which goes straight after a word, that space is one
    /// too many and is taken back. It belongs to the completion for one
    /// keystroke only, which is how long it takes for the line to be the
    /// user's again.
    pub(super) completed_space: bool,
    /// Every line the user has run, oldest first, and what up and down walk
    /// back through.
    ///
    /// Kept here rather than read from the session's history, which is not the
    /// same list: a line which never ran -- a command nobody knows, a group
    /// left open -- makes no frame there, and that is exactly the line a user
    /// reaches for, to fix it rather than type it again.
    pub(super) history: Vec<String>,
    /// The walk back through `history`, while one is; see [`Recall`].
    pub(super) recall: Option<Recall>,
}

/// Where a walk back through the lines already run has got to.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Recall {
    /// The line which was being typed when the walk started.
    ///
    /// Two things at once: what the lines walked to have to start with, so
    /// that a half-typed line narrows the walk to the lines it could become,
    /// and what esc puts back at the end of it.
    draft: String,
    /// Which line of [`Prompt::history`] is in the prompt.
    position: usize,
}

/// The candidates from [`Session::complete`], and which of them is on show.
///
/// Cycling replaces the whole prompt with a candidate as the user moves
/// through the list, so the text the prompt held first has to be kept
/// somewhere to put back if they give up on it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Cycle {
    /// What the prompt held when the cycle started; `esc` puts it back.
    original: String,
    /// Every candidate, in the order the session gave them, the line as it
    /// stands first. Never fewer than two -- a list of only that line is
    /// nothing to cycle through.
    candidates: Vec<String>,
    /// Which candidate is in the prompt.
    index: usize,
}

impl Prompt {
    /// The byte index of the character before the cursor, or `None` at the
    /// start of the input.
    fn prev_boundary(&self) -> Option<usize> {
        self.input[..self.cursor]
            .chars()
            .next_back()
            .map(|c| self.cursor - c.len_utf8())
    }

    /// The byte index just past the character under the cursor, or `None` at
    /// the end of the input.
    fn next_boundary(&self) -> Option<usize> {
        self.input[self.cursor..]
            .chars()
            .next()
            .map(|c| self.cursor + c.len_utf8())
    }

    /// Type one character at the cursor.
    fn insert(&mut self, c: char) {
        self.recall = None;
        self.input.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    /// Take pasted text into the prompt.
    ///
    /// A paste is not a key press, but it is still the user putting text in
    /// the prompt, so it ends a cycle and takes a placeholder away just as
    /// typing does.
    pub(super) fn take_paste(&mut self, text: &str) {
        self.accept_cycle();
        self.clear_placeholder();
        self.completed_space = false;
        self.paste(text);
    }

    /// Insert pasted text at the cursor.
    ///
    /// The prompt is one line, so the newlines a pasted log line or a wrapped
    /// command brings with it would corrupt the drawing: those become spaces,
    /// and the other control characters are dropped, leaving one line of text.
    fn paste(&mut self, text: &str) {
        let flattened: String = text
            .chars()
            .filter_map(|c| match c {
                '\n' | '\r' | '\t' => Some(' '),
                c if c.is_control() => None,
                c => Some(c),
            })
            .collect();

        self.recall = None;
        self.input.insert_str(self.cursor, &flattened);
        self.cursor += flattened.len();
    }

    /// Delete the character before the cursor, if there is one.
    fn backspace(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.recall = None;
            self.input.remove(prev);
            self.cursor = prev;
        }
    }

    /// Delete the character under the cursor, if there is one.
    fn delete(&mut self) {
        if self.next_boundary().is_some() {
            self.recall = None;
            self.input.remove(self.cursor);
        }
    }

    /// Move the cursor one character towards the start.
    fn move_left(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.cursor = prev;
        }
    }

    /// Move the cursor one character towards the end.
    fn move_right(&mut self) {
        if let Some(next) = self.next_boundary() {
            self.cursor = next;
        }
    }

    /// Replace the whole prompt, leaving the cursor at the end of it.
    pub(super) fn set_input(&mut self, text: String) {
        self.input = text;
        self.cursor = self.input.len();
    }

    /// Start the prompt again from `text`, giving up on any cycle, walk or
    /// placeholder, but keeping the lines already run.
    pub(super) fn restart(&mut self, text: &str) {
        *self = Prompt {
            previous: std::mem::take(&mut self.previous),
            history: std::mem::take(&mut self.history),
            ..Prompt::default()
        };
        self.set_input(text.to_owned());
    }

    /// Take the typed line, leaving a fresh prompt behind it.
    ///
    /// The prompt is cleared before the line is run rather than after: the
    /// session may draw through the view while handling it, and what it draws
    /// is the next prompt, not the line being run.
    fn take_line(&mut self) -> String {
        let line = std::mem::take(&mut self.input);
        self.cursor = 0;
        // The line about to run is the newest line there is, so whatever walk
        // was going is over: the next one starts from this line.
        self.recall = None;
        // A blank line runs nothing, so it does not take the place above the
        // prompt either -- pressing enter to look at the screen must not wipe
        // the line which put it there.
        if !line.trim().is_empty() {
            self.previous = line.clone();
            // Kept whether or not it runs: see [`Prompt::history`].
            self.history.push(line.clone());
        }

        line
    }

    /// Walk one line back through the lines already run, putting it in the
    /// prompt.
    ///
    /// The walk starts at the end of the list, so the first press lands on the
    /// line last run, and it stops at the oldest line which matches rather
    /// than stepping off the end of the list -- there is nothing further back
    /// to show, and taking the line away would be worse than not moving.
    ///
    /// `anchor` is the line which ran the frame the session's history has been
    /// walked to, when it is being walked; see [`Prompt::begin_at_anchor`].
    pub(super) fn recall_prev(&mut self, anchor: Option<&str>) {
        if self.recall.is_none() && self.begin_at_anchor(anchor) {
            return;
        }

        // A walk which has not started looks back from past the end of the
        // list, so that the first step lands on the newest line which matches.
        let (draft, position) = match &self.recall {
            Some(recall) => (recall.draft.clone(), recall.position),
            None => (self.input.clone(), self.history.len()),
        };

        let Some(position) = self.history[..position]
            .iter()
            .rposition(|line| line.starts_with(&draft))
        else {
            return;
        };

        let line = self.history[position].clone();
        self.recall = Some(Recall { draft, position });
        self.set_input(line);
    }

    /// Walk one line forward through them.
    ///
    /// Past the newest line which matches is the line the user was typing when
    /// the walk started, which ends the walk as well as the list: down is the
    /// way back to the prompt as it was, the same way esc is.
    ///
    /// Down with no walk going has nowhere to go -- the prompt is already the
    /// newest line there is -- except from the session's history, which it
    /// starts a walk at just as up does.
    pub(super) fn recall_next(&mut self, anchor: Option<&str>) {
        let Some(mut recall) = self.recall.take() else {
            self.begin_at_anchor(anchor);
            return;
        };

        let found = self.history[recall.position + 1..]
            .iter()
            .position(|line| line.starts_with(&recall.draft));

        match found {
            Some(step) => {
                recall.position += step + 1;
                let line = self.history[recall.position].clone();
                self.recall = Some(recall);
                self.set_input(line);
            }
            None => self.set_input(recall.draft),
        }
    }

    /// Start a walk at `anchor`, the line which ran the frame the session's
    /// history has been walked to. Whether one was started, which is all the
    /// keystroke does when it was.
    ///
    /// That frame is what the screen is showing, so it is where the user is,
    /// and the lines around it are the ones they mean -- not the end of the
    /// list, which is where they were before they walked back. The line goes
    /// into the prompt whichever way they pressed, and whether or not it
    /// starts with what they had typed: they asked for that frame's line.
    /// Every step after this one is filtered as usual.
    ///
    /// The list is searched from the back, so a line run more than once starts
    /// at the last time it was run.
    fn begin_at_anchor(&mut self, anchor: Option<&str>) -> bool {
        let Some(anchor) = anchor else {
            return false;
        };
        // The session's history keeps a line in its canonical form and this
        // list keeps what was typed, so `se a` is looked for as `search a`.
        let ran = |line: &String| line == anchor || canonical_line(line).as_deref() == Some(anchor);
        let Some(position) = self.history.iter().rposition(ran) else {
            return false;
        };

        let line = self.history[position].clone();
        self.recall = Some(Recall {
            draft: self.input.clone(),
            position,
        });
        self.set_input(line);
        true
    }

    /// Give up on the walk, putting back the line which was being typed when
    /// it started. Whether there was a walk to give up on.
    fn cancel_recall(&mut self) -> bool {
        match self.recall.take() {
            Some(recall) => {
                self.set_input(recall.draft);
                true
            }
            None => false,
        }
    }

    /// Act on what the session found: cycle through a list of lines, stand a
    /// placeholder in the prompt, or leave the prompt alone.
    ///
    /// The first candidate of a list is the line as it stands, which the
    /// prompt is showing already, so the cycle opens on the one after it --
    /// the first real completion -- and a list of only that one holds nothing
    /// to show. Cycling still walks over it, so tab comes back round to what
    /// was typed without the user having to leave the cycle to get there.
    ///
    /// A placeholder is not one of several, so there is nothing to cycle
    /// through and nothing to accept: it goes into the prompt as it stands,
    /// with the part the user has to write over marked as selected.
    ///
    /// Split from the asking so the tests can supply completions without a
    /// session which can produce them.
    pub(super) fn complete_with(&mut self, completion: Completion) {
        match completion {
            // Nothing to offer, which is what an empty list would say too.
            Completion::None => {}
            Completion::Suggestions(candidates) => {
                // The first candidate is the line as typed, so a list of two
                // is one completion: it is taken rather than cycled, so that
                // the next tab carries on from it instead of going back.
                if let [_, only] = candidates.as_slice() {
                    self.completed_space = only.ends_with(' ');
                    self.set_input(only.clone());
                    return;
                }
                if candidates.len() < 2 {
                    return;
                }

                self.cycle = Some(Cycle {
                    original: self.input.clone(),
                    candidates,
                    index: 1,
                });
                self.show_candidate();
            }
            Completion::Placeholder(line, len) => {
                self.set_input(line);
                // Counted off the end, since the placeholder is what was put
                // after what the user typed, and the cursor goes in front of
                // it: that is where their own text will land.
                self.placeholder = len.min(self.input.chars().count());
                self.cursor =
                    byte_offset(&self.input, self.input.chars().count() - self.placeholder);
            }
        }
    }

    /// Drop the placeholder from the prompt, leaving the line the user typed.
    ///
    /// The placeholder stands in the prompt only until the next keystroke,
    /// which replaces it: typing puts the character where it was, and enter
    /// runs the line without it. Nothing else in the prompt moves, since a
    /// placeholder is only ever put at the end.
    fn clear_placeholder(&mut self) {
        if self.placeholder == 0 {
            return;
        }

        // The cursor was left at the front of the placeholder, which is where
        // the line has to be cut.
        self.input.truncate(self.cursor);
        self.placeholder = 0;
    }

    /// Put the candidate the cycle has reached into the prompt.
    fn show_candidate(&mut self) {
        if let Some(cycle) = &self.cycle {
            let shown = cycle.candidates[cycle.index].clone();
            // A candidate which finishes a word ends in a space, which is the
            // completion's until the user types. The first candidate is the
            // line as it was typed rather than a completion of it, so a space
            // at the end of that one is the user's own.
            self.completed_space = cycle.index != 0 && shown.ends_with(' ');
            self.set_input(shown);
        }
    }

    /// Move to the next candidate, or the previous one, wrapping at each end.
    fn step_cycle(&mut self, forwards: bool) {
        if let Some(cycle) = &mut self.cycle {
            let len = cycle.candidates.len();
            // Stepping back is `+ len - 1` rather than `- 1`, which would
            // underflow at the first candidate instead of wrapping to the last.
            cycle.index = if forwards {
                (cycle.index + 1) % len
            } else {
                (cycle.index + len - 1) % len
            };
        }

        self.show_candidate();
    }

    /// Leave the cycle, keeping the candidate on show.
    fn accept_cycle(&mut self) {
        self.cycle = None;
    }

    /// Leave the cycle, putting back what the prompt held before it started.
    fn cancel_cycle(&mut self) {
        if let Some(cycle) = self.cycle.take() {
            self.completed_space = false;
            self.set_input(cycle.original);
        }
    }

    /// Draw the command input, with `message` -- what the session said about
    /// the line last run -- between that line and the prompt.
    ///
    /// `history` is [`Session::history_indicator`](crate::session::Session::history_indicator):
    /// while the user is walking the history, the line above the prompt is the
    /// line which ran the frame they have reached rather than the line they
    /// last ran, and how far through the history they are is drawn beside it.
    pub(super) fn draw(
        &self,
        frame: &mut Frame,
        area: Rect,
        focused: bool,
        message: &str,
        history: Option<(&str, usize, usize)>,
    ) {
        // Untitled, like the main panel: the prompt inside it already says what
        // it is, so the border carries the focus marks alone.
        let block = panel_block().title(panel_title("", focused));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.is_empty() {
            return;
        }

        // The history's line stands in for the line last run, rather than
        // being drawn as well: they are the same part of the panel, and the
        // one the user is looking at is the frame they have walked to.
        let previous = history.map_or(self.previous.as_str(), |(line, _, _)| line);
        let lines = self.lines(inner.width, message, previous, history.is_some());
        // The prompt is the last line, and the one the user is looking at, so
        // it is the top of the panel which is given up when there are more
        // lines than rows.
        let hidden = lines.len().saturating_sub(usize::from(inner.height));
        let prompt_row = u16::try_from(lines.len() - hidden - 1).unwrap_or(u16::MAX);
        let text: Vec<Line> = lines[hidden..].iter().map(Line::raw).collect();
        frame.render_widget(Paragraph::new(text), inner);

        // Which frame of how many, against the right edge of the row the
        // frame's line is drawn on -- the first line of the panel, which is
        // only on the screen when nothing has been scrolled off the top.
        if let Some((_, n, m)) = history
            && hidden == 0
            && !lines.is_empty()
        {
            draw_position(frame, inner, inner.y, n, m);
        }

        let y = inner.y.saturating_add(prompt_row).min(inner.bottom() - 1);

        // What is typed is drawn in what is left of the row once the `PROMPT`,
        // and the indicator while there is one, have had their share.
        let mut field = Rect {
            y,
            height: 1,
            ..inner
        };
        let prompt_width = columns(PROMPT).min(inner.width);
        field.x += prompt_width;
        field.width -= prompt_width;

        if let Some(cycle) = &self.cycle {
            // Which candidate of how many, against the right edge of the
            // prompt's own row, and a space clear of the candidate.
            let index = if cycle.index == 0 {
                cycle.candidates.len()
            } else {
                cycle.index
            };
            let width = draw_position(frame, inner, y, index, cycle.candidates.len());
            field.width = field.width.saturating_sub(width + 1);
        }

        // A placeholder is drawn as selected text, which is what says it is
        // there to be written over rather than to be kept.
        let (typed, placeholder) = if self.placeholder > 0 {
            self.input.split_at(self.cursor)
        } else {
            (self.input.as_str(), "")
        };
        let line = Line::from(vec![Span::raw(typed), Span::raw(placeholder).reversed()]);
        let scroll = self.scroll_to_cursor(field.width);
        frame.render_widget(Paragraph::new(line).scroll((0, scroll)), field);

        // No cursor while cycling: the prompt holds a candidate rather than
        // anything the user typed, so there is nowhere in it to point at, and
        // leaving the cursor behind would suggest otherwise.
        if self.cycle.is_some() {
            return;
        }

        // Nor while a placeholder is selected. The cursor would sit on the
        // first character of the selection and invert it back, leaving one
        // character of the placeholder drawn the other way round from the
        // rest of it; the selection already says where what is typed will go.
        if self.placeholder > 0 {
            return;
        }

        let before = columns(&self.input[..self.cursor]) - scroll;
        let x = field.x.saturating_add(before).min(inner.right() - 1);
        frame.set_cursor_position((x, y));
    }

    /// Scroll the input no further than it takes to have the cursor in a field
    /// `width` columns wide, and give back where that leaves it.
    ///
    /// Moving only when the cursor would leave the field is what follows the
    /// end of the line as it is typed, and what leaves the line alone while
    /// the user edits a part of it they have gone back to.
    fn scroll_to_cursor(&self, width: u16) -> u16 {
        let total = columns(&self.input);
        let cursor = columns(&self.input[..self.cursor]);
        // The cursor is in front of a placeholder, which has to be read to be
        // any use.
        let end = if self.placeholder > 0 { total } else { cursor };
        // The scroll which has `column` in the last column of the field.
        let showing = |column: u16| column.saturating_add(1).saturating_sub(width);

        let scroll = self
            .scroll
            .get()
            // A line cut short or replaced does not leave the field empty with
            // the text off the left of it. The end of the line is a column of
            // its own, for the cursor.
            .min(showing(total))
            .max(showing(end))
            .min(cursor);
        self.scroll.set(scroll);
        scroll
    }

    /// The input panel's lines, top to bottom: `previous` -- the line last
    /// run, or the one history navigation has reached -- what the session said
    /// about it, and the [`PROMPT`] the line being typed is drawn after.
    ///
    /// Only the lines which have something in them, so the prompt starts at
    /// the top of an empty panel and moves down as the lines above it appear;
    /// the last line is always the prompt.
    fn lines(&self, width: u16, message: &str, previous: &str, walking: bool) -> Vec<String> {
        let mut lines = Vec::new();

        // The row is there while the history is being walked even with no line
        // to put on it: the oldest frame is where the session started, which no
        // line reached, and the row is where the indicator saying which frame
        // it is goes.
        if !previous.is_empty() || walking {
            lines.push(format!("{PROMPT}{previous}"));
        }

        if !message.is_empty() {
            // Indented to the width of the prompt rather than given one: the
            // message is the session talking, not a line the user typed. It is
            // wrapped in the width left over, so the indent cannot push it past
            // the panel's edge; `wrap` indents its own continuation lines
            // again, which sets them apart from the start of the message.
            let indent = " ".repeat(PROMPT.len());
            let room = width.saturating_sub(u16::try_from(PROMPT.len()).unwrap_or(u16::MAX));
            lines.extend(wrap(message, room).lines().map(|l| format!("{indent}{l}")));
        }

        lines.push(PROMPT.to_owned());

        lines
    }

    /// Handle a key while the command input has the focus: everything which
    /// types, edits, completes or runs the line.
    ///
    /// The three things the prompt cannot do alone come back as an [`Action`]
    /// for the caller, which has the session, to carry out.
    pub(super) fn handle_key(&mut self, key: KeyEvent) -> Option<Action> {
        // A placeholder is the session's text rather than the user's, and it
        // lasts until the next key: the keys which put something in the line
        // put it where the placeholder was, and the ones which do not leave
        // the line the user typed. Either way it goes before the key is
        // handled, so nothing has to know it was there.
        self.clear_placeholder();

        // While cycling, tab and the arrows walk the candidates and esc gives
        // up on them; every other key takes the candidate on show and then
        // does what it always does, so cycling never swallows a keystroke.
        //
        // Tab is the key which started the cycle, so it is the one the user
        // presses again to see the next candidate. Without it here it would
        // take the candidate on show and then ask the session to complete
        // that, which finds nothing to offer -- the list would never get past
        // its first entry.
        if self.cycle.is_some() {
            match key.code {
                KeyCode::Up | KeyCode::BackTab => {
                    self.step_cycle(false);
                    return None;
                }
                KeyCode::Down | KeyCode::Tab => {
                    self.step_cycle(true);
                    return None;
                }
                KeyCode::Esc => {
                    self.cancel_cycle();
                    return None;
                }
                _ => self.accept_cycle(),
            }
        }

        // The space a completion left at the end of the prompt is only the
        // completion's until the next key, whatever that key turns out to be.
        let completed_space = std::mem::take(&mut self.completed_space);

        match key.code {
            KeyCode::Char(c) => {
                // The characters which follow a word directly: another space
                // would be a second one, and punctuation goes tight against
                // the word it separates or closes.
                if completed_space
                    && matches!(c, ' ' | ',' | ':' | ')')
                    && self.cursor == self.input.len()
                    && self.input.ends_with(' ')
                {
                    self.backspace();
                }
                self.insert(c);
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.move_left(),
            KeyCode::Right => self.move_right(),
            KeyCode::Home => self.cursor = 0,
            KeyCode::End => self.cursor = self.input.len(),
            KeyCode::Enter => return Some(Action::Submit(self.take_line())),
            // Back and forth through the lines already run. The caller has the
            // session, which is where the anchor comes from, so the keys go
            // out and come back rather than being handled here.
            KeyCode::Up => return Some(Action::RecallPrev),
            KeyCode::Down => return Some(Action::RecallNext),
            KeyCode::Tab => return Some(Action::Complete(self.input.clone())),
            // Esc reaches the session only once nothing here has a use for it:
            // a cycle takes it first, above, then a walk back through the
            // lines already run, and what is left is the session's history and
            // the side bar, in that order.
            KeyCode::Esc => {
                if self.cancel_recall() {
                    return None;
                }
                return Some(Action::Close);
            }
            _ => {}
        }

        None
    }
}

/// `n/m` at the right end of row `y` of `inner`: where in a list of `m` the
/// prompt is, as a walk through the history or a cycle through completions.
/// Gives back how wide it is.
fn draw_position(frame: &mut Frame, inner: Rect, y: u16, n: usize, m: usize) -> u16 {
    let indicator = format!("{n}/{m}");
    let width = u16::try_from(indicator.chars().count())
        .unwrap_or(u16::MAX)
        .min(inner.width);
    let area = Rect::new(inner.right() - width, y, width, 1);
    frame.render_widget(Paragraph::new(indicator).right_aligned(), area);
    width
}

/// How many columns `text` takes on the screen.
fn columns(text: &str) -> u16 {
    u16::try_from(Span::raw(text).width()).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use ratatui::crossterm::event::KeyModifiers;

    use super::*;

    /// A prompt with nothing typed into it yet.
    fn prompt() -> Prompt {
        Prompt::default()
    }

    /// Press one key, dropping whatever it asks of the session: the tests here
    /// are about what the prompt does with a key, not what the session makes
    /// of the line afterwards.
    fn press(prompt: &mut Prompt, code: KeyCode) {
        let _ = prompt.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
    }

    /// A prompt which has run each of these lines, as typing them and
    /// pressing enter does.
    fn ran(lines: &[&str]) -> Prompt {
        let mut prompt = prompt();
        for line in lines {
            prompt.set_input((*line).to_owned());
            press(&mut prompt, KeyCode::Enter);
        }
        prompt
    }

    /// Walk back through the lines already run, with no frame to start at.
    fn recall_prev(prompt: &mut Prompt) {
        prompt.recall_prev(None);
    }

    /// Walk forward through them.
    fn recall_next(prompt: &mut Prompt) {
        prompt.recall_next(None);
    }

    /// Feed key presses to a fresh prompt, as the TUI would.
    fn typed(codes: &[KeyCode]) -> Prompt {
        let mut prompt = prompt();
        for &code in codes {
            press(&mut prompt, code);
        }
        prompt
    }

    /// Feed the characters of `text` to a prompt, one key press each.
    fn type_str(prompt: &mut Prompt, text: &str) {
        for c in text.chars() {
            press(prompt, KeyCode::Char(c));
        }
    }

    /// Candidates, as `Session::complete` would give them back.
    fn candidates(names: &[&str]) -> Vec<String> {
        names.iter().map(|&s| s.to_owned()).collect()
    }

    /// The same, as the session would hand them over.
    fn suggestions(names: &[&str]) -> Completion {
        Completion::Suggestions(candidates(names))
    }

    #[test]
    fn typing_goes_to_the_command_input() {
        let prompt = typed(&[KeyCode::Char('h'), KeyCode::Char('i')]);
        assert_eq!(prompt.input, "hi");
    }

    #[test]
    fn backspace_deletes_the_last_character() {
        let prompt = typed(&[KeyCode::Char('h'), KeyCode::Char('i'), KeyCode::Backspace]);
        assert_eq!(prompt.input, "h");
        assert_eq!(prompt.cursor, 1);

        // Backspacing an empty input is not an error.
        let prompt = typed(&[KeyCode::Backspace]);
        assert_eq!(prompt.input, "");
        assert_eq!(prompt.cursor, 0);
    }

    #[test]
    fn typing_inserts_at_the_cursor() {
        let mut prompt = prompt();
        type_str(&mut prompt, "helo");
        press(&mut prompt, KeyCode::Left);
        type_str(&mut prompt, "l");

        assert_eq!(prompt.input, "hello");
        // The typed character pushes the cursor along with it, so the rest of
        // a word can be typed in without moving right again.
        assert_eq!(prompt.cursor, 4);
    }

    #[test]
    fn the_cursor_stops_at_both_ends() {
        let mut prompt = prompt();
        type_str(&mut prompt, "hi");

        for _ in 0..5 {
            press(&mut prompt, KeyCode::Left);
        }
        assert_eq!(prompt.cursor, 0);

        for _ in 0..5 {
            press(&mut prompt, KeyCode::Right);
        }
        assert_eq!(prompt.cursor, 2);
    }

    #[test]
    fn home_and_end_move_the_cursor_to_either_end_of_the_line() {
        let mut prompt = prompt();
        type_str(&mut prompt, "héllo");

        press(&mut prompt, KeyCode::Home);
        assert_eq!(prompt.cursor, 0);

        // A byte index, so the two-byte `é` makes the end 6 rather than 5.
        press(&mut prompt, KeyCode::End);
        assert_eq!(prompt.cursor, 6);
    }

    #[test]
    fn backspace_and_delete_take_the_characters_either_side_of_the_cursor() {
        let mut prompt = prompt();
        type_str(&mut prompt, "abc");
        press(&mut prompt, KeyCode::Left);

        // Cursor between `b` and `c`: backspace takes the `b`, delete the `c`.
        press(&mut prompt, KeyCode::Backspace);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("ac", 1));

        press(&mut prompt, KeyCode::Delete);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("a", 1));

        // Delete at the end of the input has nothing to take.
        press(&mut prompt, KeyCode::Delete);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("a", 1));
    }

    #[test]
    fn editing_moves_a_whole_character_at_a_time() {
        // The cursor is a byte index, so a character which is more than one
        // byte would leave it mid-character if it moved by bytes.
        let mut prompt = prompt();
        type_str(&mut prompt, "é中");
        assert_eq!(prompt.cursor, 5);

        press(&mut prompt, KeyCode::Left);
        assert_eq!(prompt.cursor, 2);
        press(&mut prompt, KeyCode::Backspace);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("中", 0));

        press(&mut prompt, KeyCode::Delete);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("", 0));
    }

    #[test]
    fn pasted_text_lands_at_the_cursor() {
        let mut prompt = prompt();
        type_str(&mut prompt, "ac");
        press(&mut prompt, KeyCode::Left);
        prompt.take_paste("b");

        assert_eq!((prompt.input.as_str(), prompt.cursor), ("abc", 2));
    }

    #[test]
    fn a_paste_is_flattened_onto_the_one_line_of_the_prompt() {
        // Copying a log line brings its newline along, and the prompt has only
        // the one line to put it on.
        let mut prompt = prompt();
        prompt.take_paste("one\ntwo\u{7}\n");

        assert_eq!(prompt.input, "one two ");
        assert_eq!(prompt.cursor, prompt.input.len());
    }

    #[test]
    fn the_space_a_completion_left_is_taken_back_by_what_follows_a_word() {
        // The completion put the space there ready for the next argument, so
        // a space of the user's own would be a second one.
        let mut spaced = prompt();
        type_str(&mut spaced, "so");
        spaced.complete_with(suggestions(&["so", "sort "]));
        assert_eq!(spaced.input, "sort ");
        type_str(&mut spaced, " ");
        assert_eq!((spaced.input.as_str(), spaced.cursor), ("sort ", 5));

        // The punctuation which separates or closes arguments goes straight
        // against the word rather than a space away from it.
        for (c, expected) in [(',', "sort,"), (':', "sort:"), (')', "sort)")] {
            let mut punctuated = prompt();
            type_str(&mut punctuated, "so");
            punctuated.complete_with(suggestions(&["so", "sort "]));
            press(&mut punctuated, KeyCode::Char(c));
            assert_eq!(punctuated.input, expected);
        }
    }

    #[test]
    fn a_space_the_user_typed_is_left_where_it_is() {
        // Only the completion's own space is taken back: a space the user
        // typed is part of the line, and a second one after it is theirs too.
        let mut own = prompt();
        type_str(&mut own, "sort ");
        type_str(&mut own, ",");
        assert_eq!(own.input, "sort ,");

        // The space belongs to the completion for one keystroke: a letter
        // after it makes the rest of the line the user's again.
        let mut typed_on = prompt();
        typed_on.complete_with(suggestions(&["so", "sort "]));
        type_str(&mut typed_on, "a,");
        assert_eq!(typed_on.input, "sort a,");

        // And the first candidate is the line as it was typed, so the space
        // at the end of that one is not the completion's to take back.
        let mut cycled = prompt();
        type_str(&mut cycled, "sort ");
        cycled.complete_with(suggestions(&["sort ", "sort time ", "sort date "]));
        press(&mut cycled, KeyCode::Tab);
        press(&mut cycled, KeyCode::Tab);
        assert_eq!(cycled.input, "sort ");
        press(&mut cycled, KeyCode::Char(','));
        assert_eq!(cycled.input, "sort ,");
    }

    #[test]
    fn nothing_to_complete_leaves_the_prompt_alone() {
        // `Completion::None` is a list with nothing in it by another name:
        // the prompt keeps what was typed, and there is nothing to cycle.
        let mut prompt = prompt();
        type_str(&mut prompt, "xyz");
        prompt.complete_with(Completion::None);

        assert_eq!((prompt.input.as_str(), prompt.cursor), ("xyz", 3));
        assert!(prompt.cycle.is_none());
        assert_eq!(prompt.placeholder, 0);
    }

    #[test]
    fn no_completions_leave_the_prompt_alone() {
        let mut prompt = prompt();
        type_str(&mut prompt, "xyz");
        prompt.complete_with(suggestions(&[]));

        assert_eq!((prompt.input.as_str(), prompt.cursor), ("xyz", 3));
        assert!(prompt.cycle.is_none());

        // The line as it stands and nothing else: a list which holds only
        // what the prompt is already showing has nothing to offer.
        prompt.complete_with(suggestions(&["xyz"]));
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("xyz", 3));
        assert!(prompt.cycle.is_none());
    }

    #[test]
    fn a_single_completion_replaces_the_prompt() {
        let mut prompt = prompt();
        type_str(&mut prompt, "he");
        prompt.complete_with(suggestions(&["he", "help"]));

        assert_eq!(prompt.input, "help");
        // Ready to keep typing where the completion left off.
        assert_eq!(prompt.cursor, 4);
        // Taken rather than cycled: the next tab asks for what comes after
        // it instead of going back to what was typed.
        assert!(prompt.cycle.is_none());
        let next = prompt.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert!(matches!(next, Some(Action::Complete(line)) if line == "help"));
    }

    #[test]
    fn several_completions_are_cycled_through() {
        let mut prompt = prompt();
        type_str(&mut prompt, "e");
        prompt.complete_with(suggestions(&["e", "exit", "export", "echo"]));
        assert_eq!(prompt.input, "exit");

        press(&mut prompt, KeyCode::Down);
        assert_eq!(prompt.input, "export");
        press(&mut prompt, KeyCode::Down);
        assert_eq!(prompt.input, "echo");

        // Both directions wrap, and the line as it stands is walked over on
        // the way round rather than skipped: it is one of the things the user
        // may want back.
        press(&mut prompt, KeyCode::Down);
        assert_eq!(prompt.input, "e");
        press(&mut prompt, KeyCode::Down);
        assert_eq!(prompt.input, "exit");
        press(&mut prompt, KeyCode::Up);
        assert_eq!(prompt.input, "e");
    }

    #[test]
    fn esc_puts_back_what_was_typed_before_the_cycle() {
        let mut prompt = prompt();
        type_str(&mut prompt, "e");
        prompt.complete_with(suggestions(&["e", "exit", "export"]));
        press(&mut prompt, KeyCode::Down);

        press(&mut prompt, KeyCode::Esc);
        assert_eq!((prompt.input.as_str(), prompt.cursor), ("e", 1));
        assert!(prompt.cycle.is_none());
    }

    #[test]
    fn any_other_key_takes_the_candidate_and_is_still_handled() {
        let mut prompt = prompt();
        prompt.complete_with(suggestions(&["", "exit", "export"]));

        // The keystroke which ends the cycle is not swallowed by ending it.
        press(&mut prompt, KeyCode::Char('!'));
        assert_eq!(prompt.input, "exit!");
        assert!(prompt.cycle.is_none());

        // And the candidate stays put once the cycle is over: esc no longer
        // has anything to go back to.
        press(&mut prompt, KeyCode::Esc);
        assert_eq!(prompt.input, "exit!");
    }

    #[test]
    fn a_paste_ends_a_cycle_as_typing_does() {
        let mut prompt = prompt();
        prompt.complete_with(suggestions(&["", "exit", "export"]));
        prompt.take_paste(" now");

        assert_eq!(prompt.input, "exit now");
        assert!(prompt.cycle.is_none());
    }

    #[test]
    fn up_puts_the_line_last_run_back_in_the_prompt() {
        // The first press lands on the newest line rather than the one before
        // it: nothing has been walked to yet for it to step back from.
        let mut prompt = ran(&["one", "two", "three"]);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "three");
        // With the cursor at the end of it, which is where the user carries on
        // typing from.
        assert_eq!(prompt.cursor, 5);

        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "two");
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "one");
    }

    #[test]
    fn up_at_the_oldest_line_stays_on_it() {
        // Keeping no debt at the top: pressing up there must not have to be
        // undone by as many presses of down before anything moves, and taking
        // the line away would be worse than not moving.
        let mut prompt = ran(&["one", "two"]);
        for _ in 0..5 {
            recall_prev(&mut prompt);
        }
        assert_eq!(prompt.input, "one");

        recall_next(&mut prompt);
        assert_eq!(prompt.input, "two");
    }

    #[test]
    fn down_past_the_newest_line_puts_back_the_line_being_typed() {
        // Down is the way back to the prompt as it was, so the walk ends where
        // it started -- with the half-typed line, not with an empty prompt.
        let mut prompt = ran(&["two", "ten"]);
        prompt.set_input("t".to_owned());

        recall_prev(&mut prompt);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "two");
        recall_next(&mut prompt);
        assert_eq!(prompt.input, "ten");
        recall_next(&mut prompt);
        assert_eq!(prompt.input, "t");
        assert_eq!(prompt.recall, None);
    }

    #[test]
    fn down_with_no_walk_going_does_nothing() {
        // The prompt is already the newest line there is.
        let mut prompt = ran(&["one"]);
        prompt.set_input("half".to_owned());
        recall_next(&mut prompt);
        assert_eq!(prompt.input, "half");
        assert_eq!(prompt.recall, None);
    }

    #[test]
    fn up_with_nothing_run_yet_does_nothing() {
        let mut prompt = prompt();
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "");
        // And no walk was started, so esc is still the session's to have.
        assert_eq!(prompt.recall, None);
    }

    #[test]
    fn only_the_lines_which_start_with_what_is_typed_are_walked_to() {
        // A half-typed line is the user saying which lines they mean, the way
        // a terminal's history search does: the rest are stepped over.
        let mut prompt = ran(&["sort time", "search foo", "sort level"]);
        prompt.set_input("so".to_owned());

        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "sort level");
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "sort time");
        // And the walk back stops there rather than reaching `search foo`.
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "sort time");

        // Forward again over the same lines, and back to what was typed.
        recall_next(&mut prompt);
        assert_eq!(prompt.input, "sort level");
        recall_next(&mut prompt);
        assert_eq!(prompt.input, "so");
    }

    #[test]
    fn what_was_typed_keeps_choosing_the_lines_for_the_whole_walk() {
        // The prompt holds a line from the list once the walk starts, so the
        // text it is matching against has to be the one kept from the start --
        // matching the line on show would only ever find that line.
        let mut prompt = ran(&["sort time", "sort level"]);
        prompt.set_input("sort ".to_owned());

        recall_prev(&mut prompt);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "sort time");
    }

    #[test]
    fn esc_puts_back_the_line_being_typed() {
        let mut prompt = ran(&["one", "half two"]);
        prompt.set_input("hal".to_owned());
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "half two");

        press(&mut prompt, KeyCode::Esc);
        assert_eq!(prompt.input, "hal");
        assert_eq!(prompt.cursor, 3);
        assert_eq!(prompt.recall, None);
    }

    #[test]
    fn esc_is_only_the_walks_while_there_is_one() {
        // Esc has the side bar and the session's history to close as well, so
        // it only stops here while there is a walk to give up on.
        let mut prompt = ran(&["one"]);
        prompt.set_input("o".to_owned());
        assert!(matches!(
            prompt.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)),
            Some(Action::Close)
        ));

        recall_prev(&mut prompt);
        assert!(
            prompt
                .handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
                .is_none()
        );
    }

    #[test]
    fn editing_a_line_walked_to_makes_it_the_users_own() {
        // The line is theirs to change, and once changed it is what the next
        // walk is matched against -- not the line they had before this one.
        let mut prompt = ran(&["sort time", "search foo"]);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "search foo");

        press(&mut prompt, KeyCode::Backspace);
        assert_eq!(prompt.recall, None);
        // So esc has nothing to put back, and up searches for the edited line.
        press(&mut prompt, KeyCode::Esc);
        assert_eq!(prompt.input, "search fo");
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "search foo");
    }

    #[test]
    fn a_key_which_changes_nothing_leaves_the_walk_alone() {
        // Backspace at the start of the line and delete at the end of it type
        // nothing, so the line on show is still the list's rather than the
        // user's; nor does moving the cursor through it change it.
        let mut prompt = ran(&["one"]);
        recall_prev(&mut prompt);

        prompt.cursor = 0;
        press(&mut prompt, KeyCode::Backspace);
        press(&mut prompt, KeyCode::Right);
        assert_eq!(prompt.input, "one");
        assert!(prompt.recall.is_some());
    }

    #[test]
    fn running_a_line_ends_the_walk_and_joins_the_list() {
        let mut prompt = ran(&["one", "two"]);
        recall_prev(&mut prompt);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "one");

        press(&mut prompt, KeyCode::Enter);
        assert_eq!(prompt.recall, None);
        // The line which just ran is the newest there is, whether or not it
        // was already in the list.
        assert_eq!(prompt.history, ["one", "two", "one"]);
        recall_prev(&mut prompt);
        assert_eq!(prompt.input, "one");
    }

    #[test]
    fn a_blank_line_is_not_kept() {
        // Enter at an empty prompt runs nothing, so there is nothing to get
        // back -- and a list of blank lines would be in the way of the lines
        // which are worth walking to.
        let prompt = ran(&["one", "", "  "]);
        assert_eq!(prompt.history, ["one"]);
    }

    #[test]
    fn a_walk_from_a_frame_starts_at_the_line_which_ran_it() {
        // The frame the session's history has been walked to is what the
        // screen is showing, so the lines around it are the ones the user
        // means -- not the end of the list, which is where they were before
        // they walked back.
        let mut prompt = ran(&["one", "two", "three"]);
        prompt.recall_prev(Some("two"));
        assert_eq!(prompt.input, "two");
        // The first press only lands there; the next one steps from it.
        prompt.recall_prev(Some("two"));
        assert_eq!(prompt.input, "one");

        // Down starts a walk there just the same, since the frame is where the
        // user is either way.
        let mut prompt = ran(&["one", "two", "three"]);
        prompt.recall_next(Some("two"));
        assert_eq!(prompt.input, "two");
        prompt.recall_next(Some("two"));
        assert_eq!(prompt.input, "three");
    }

    #[test]
    fn the_frames_line_goes_in_whether_or_not_it_matches_what_was_typed() {
        // The user asked for that frame's line by walking to it; the filter is
        // for the steps they take from there.
        let mut prompt = ran(&["sort time", "search foo", "sort level"]);
        prompt.set_input("so".to_owned());
        prompt.recall_prev(Some("search foo"));
        assert_eq!(prompt.input, "search foo");

        prompt.recall_prev(Some("search foo"));
        assert_eq!(prompt.input, "sort time");
        // And esc still puts back what was being typed.
        press(&mut prompt, KeyCode::Esc);
        assert_eq!(prompt.input, "so");
    }

    #[test]
    fn a_line_run_more_than_once_is_started_at_its_latest_run() {
        // Which is the frame the user is most likely looking at, and the only
        // one of the two a line can be told apart by.
        let mut prompt = ran(&["one", "two", "one", "three"]);
        prompt.recall_prev(Some("one"));
        prompt.recall_next(Some("one"));
        assert_eq!(prompt.input, "three");
    }

    #[test]
    fn a_walk_starts_at_the_frame_s_line_however_it_was_typed() {
        let mut prompt = ran(&["se   foo", "sort time"]);
        prompt.recall_prev(Some("search foo"));
        assert_eq!(prompt.input, "se   foo");
    }

    #[test]
    fn a_walk_already_going_is_not_restarted_at_the_frame() {
        // The anchor is where a walk begins, not somewhere it is dragged back
        // to on every press: the user is stepping through the list now.
        let mut prompt = ran(&["one", "two", "three"]);
        prompt.recall_prev(Some("three"));
        prompt.recall_prev(Some("three"));
        assert_eq!(prompt.input, "two");
        prompt.recall_prev(Some("three"));
        assert_eq!(prompt.input, "one");
    }
}
