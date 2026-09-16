//! The command input: the line being typed, and everything which types,
//! edits, completes or runs it.
//!
//! Split from the rest of the TUI because it is the one panel with state of
//! its own -- a cursor, a completion cycle, a placeholder -- and because
//! nothing but running a line needs the session, so the editing can be tested
//! on its own.

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::style::Stylize;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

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
    /// Nothing here wanted the key: esc, which closes the side bar.
    Close,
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

        self.input.insert_str(self.cursor, &flattened);
        self.cursor += flattened.len();
    }

    /// Delete the character before the cursor, if there is one.
    fn backspace(&mut self) {
        if let Some(prev) = self.prev_boundary() {
            self.input.remove(prev);
            self.cursor = prev;
        }
    }

    /// Delete the character under the cursor, if there is one.
    fn delete(&mut self) {
        if self.next_boundary().is_some() {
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

    /// Take the typed line, leaving a fresh prompt behind it.
    ///
    /// The prompt is cleared before the line is run rather than after: the
    /// session may draw through the view while handling it, and what it draws
    /// is the next prompt, not the line being run.
    fn take_line(&mut self) -> String {
        let line = std::mem::take(&mut self.input);
        self.cursor = 0;
        // A blank line runs nothing, so it does not take the place above the
        // prompt either -- pressing enter to look at the screen must not wipe
        // the line which put it there.
        if !line.trim().is_empty() {
            self.previous = line.clone();
        }

        line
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
                self.cursor = byte_at(&self.input, self.input.chars().count() - self.placeholder);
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
    pub(super) fn draw(&self, frame: &mut Frame, area: Rect, focused: bool, message: &str) {
        // Untitled, like the main panel: the prompt inside it already says what
        // it is, so the border carries the focus marks alone.
        let block = panel_block().title(panel_title("", focused));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        if inner.is_empty() {
            return;
        }

        let lines = self.lines(inner.width, message);
        // The prompt is the last line, and the one the user is looking at, so
        // it is the top of the panel which is given up when there are more
        // lines than rows.
        let hidden = lines.len().saturating_sub(usize::from(inner.height));
        let prompt_row = u16::try_from(lines.len() - hidden - 1).unwrap_or(u16::MAX);
        let mut text: Vec<Line> = lines[hidden..].iter().map(Line::raw).collect();
        // A placeholder is drawn as selected text, which is what says it is
        // there to be written over rather than to be kept. It is at the end
        // of the prompt, which is the last line and the only one never
        // wrapped, so the split is a count back from the end of it.
        if self.placeholder > 0
            && let Some(line) = lines.last()
            && let Some(last) = text.last_mut()
        {
            let split = byte_at(line, line.chars().count() - self.placeholder);
            *last = Line::from(vec![
                Span::raw(&line[..split]),
                Span::raw(&line[split..]).reversed(),
            ]);
        }
        frame.render_widget(Paragraph::new(text), inner);

        let y = inner.y.saturating_add(prompt_row).min(inner.bottom() - 1);

        if let Some(cycle) = &self.cycle {
            // Which candidate of how many, against the right edge of the
            // prompt's own row and drawn last, so that a long candidate runs
            // under it rather than over it.
            let index = if cycle.index == 0 {
                cycle.candidates.len()
            } else {
                cycle.index
            };
            let indicator = format!("{}/{}", index, cycle.candidates.len());
            let width = u16::try_from(indicator.chars().count())
                .unwrap_or(u16::MAX)
                .min(inner.width);
            let area = Rect::new(inner.right() - width, y, width, 1);
            frame.render_widget(Paragraph::new(indicator).right_aligned(), area);

            // No cursor while cycling: the prompt holds a candidate rather
            // than anything the user typed, so there is nowhere in it to point
            // at, and leaving the cursor behind would suggest otherwise.
            return;
        }

        // Nor while a placeholder is selected. The cursor would sit on the
        // first character of the selection and invert it back, leaving one
        // character of the placeholder drawn the other way round from the
        // rest of it; the selection already says where what is typed will go.
        if self.placeholder > 0 {
            return;
        }

        // Counting characters is only right while the input is narrow enough
        // to fit and plain enough for one column per character; scrolling and
        // wide characters are for when the input actually does something.
        let before = u16::try_from(self.input[..self.cursor].chars().count()).unwrap_or(u16::MAX);
        let offset = u16::try_from(PROMPT.len())
            .unwrap_or(u16::MAX)
            .saturating_add(before);
        let x = inner.x.saturating_add(offset).min(inner.right() - 1);
        frame.set_cursor_position((x, y));
    }

    /// The input panel's lines, top to bottom: the line last run, what the
    /// session said about it, and the line being typed.
    ///
    /// Only the lines which have something in them, so the prompt starts at
    /// the top of an empty panel and moves down as the lines above it appear;
    /// the last line is always the prompt.
    fn lines(&self, width: u16, message: &str) -> Vec<String> {
        let mut lines = Vec::new();

        if !self.previous.is_empty() {
            lines.push(format!("{PROMPT}{}", self.previous));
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

        lines.push(format!("{PROMPT}{}", self.input));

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
            KeyCode::Enter => return Some(Action::Submit(self.take_line())),
            KeyCode::Tab => return Some(Action::Complete(self.input.clone())),
            // Esc reaches the session only once nothing here has a use for it:
            // a cycle takes it first, above, and closing the side bar is what
            // is left, as it is from any other panel.
            KeyCode::Esc => return Some(Action::Close),
            _ => {}
        }

        None
    }
}

/// The byte the `n`th character of `text` starts at, or the end of it.
///
/// Positions in the prompt are counted in characters, the way the cursor
/// moves through it; slicing the line needs bytes.
fn byte_at(text: &str, n: usize) -> usize {
    text.char_indices()
        .nth(n)
        .map_or(text.len(), |(byte, _)| byte)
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
        cycled.complete_with(suggestions(&["sort ", "sort time "]));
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
        // The cycle stays open on the one completion, so tab goes back to
        // what was typed without esc having to.
        press(&mut prompt, KeyCode::Down);
        assert_eq!(prompt.input, "he");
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
}
