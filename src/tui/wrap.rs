//! Breaking text into the lines a panel has room for.
//!
//! `Paragraph` can wrap on its own, but with nothing to say about how a
//! continuation line starts; a wrapped line here is indented so that it reads
//! as part of the line above.

use std::mem;

/// The indent on the continuation lines of a wrapped line, so that they read
/// as part of the line above rather than as another line of their own.
const INDENT: &str = "  ";

/// Break `text` into lines of at most `width` columns, indenting the
/// continuations of any line which had to be split.
///
/// Widths are counted in characters, as the cursor placement in `draw_input`
/// counts them: one column per character, until wide characters are worth
/// handling.
pub(super) fn wrap(text: &str, width: u16) -> String {
    // Nothing fits in no columns at all, and every rule below would divide
    // that nothing up further.
    if width == 0 {
        return text.to_owned();
    }

    let mut lines = Vec::new();
    for line in text.split('\n') {
        wrap_line(line, usize::from(width), &mut lines);
    }

    lines.join("\n")
}

/// Wrap one line, pushing the lines it becomes onto `out`.
fn wrap_line(line: &str, width: usize, out: &mut Vec<String>) {
    // A line which fits is passed on as it stands, whitespace and all: only a
    // line which has to be broken is rebuilt from its words, and rebuilding
    // loses the runs of spaces inside it.
    if line.chars().count() <= width {
        out.push(line.to_owned());
        return;
    }

    // The indent has to leave room for a character after it, so a panel as
    // narrow as the indent goes without one.
    let indent = if width > INDENT.chars().count() {
        INDENT
    } else {
        ""
    };

    let before = out.len();
    let mut current = String::new();
    let mut len = 0;
    // Whether `current` holds a word yet, which is what decides both the
    // space in front of the next one and whether starting a new line would
    // make any progress.
    let mut started = false;

    for word in line.split_whitespace() {
        let mut rest = word;
        while !rest.is_empty() {
            let gap = usize::from(started);
            // Saturating because a line filled exactly to the width has room
            // for neither the space nor the word after it; that is a full
            // line, not an error.
            let available = width.saturating_sub(len + gap);

            if rest.chars().count() <= available {
                if started {
                    current.push(' ');
                }
                current.push_str(rest);
                len += gap + rest.chars().count();
                started = true;
                break;
            }

            if !started {
                // A word wider than the panel: broken at the edge, since
                // moving it to a line of its own would not make it fit
                // there either. `available` is never 0 on an empty line, so
                // this always gets somewhere.
                let taken: String = rest.chars().take(available).collect();
                rest = &rest[taken.len()..];
                current.push_str(&taken);
            }

            out.push(mem::take(&mut current));
            current.push_str(indent);
            len = indent.chars().count();
            started = false;
        }
    }

    if started {
        out.push(current);
    } else if out.len() == before {
        // A line of nothing but whitespace, too long to have been passed
        // through: it still has to leave a line behind, or the lines below
        // it would move up.
        out.push(String::new());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cmd::HelpSidebar;
    use crate::session::SidebarController;

    #[test]
    fn a_line_which_fits_is_left_as_it_is() {
        // Including the blank line the help text puts under its heading:
        // dropping it would close the gap up.
        let text = "Commands:\n\n`exit`: leave";
        assert_eq!(wrap(text, 20), text);
    }

    #[test]
    fn a_line_too_long_for_the_width_breaks_at_a_space() {
        assert_eq!(wrap("one two three", 7), "one two\n  three");
    }

    #[test]
    fn every_continuation_is_indented_not_just_the_second_line() {
        // Three lines out of one, so that a rule which only indents the line
        // after the first is not enough to pass.
        assert_eq!(wrap("aaa bbb ccc ddd", 7), "aaa bbb\n  ccc\n  ddd");
    }

    #[test]
    fn only_the_lines_which_are_too_long_are_touched() {
        // The short line keeps its own spacing; the long one is rebuilt from
        // its words, so the run of spaces inside it does not survive.
        assert_eq!(wrap("a  b\nlong  line here", 9), "a  b\nlong line\n  here");
    }

    #[test]
    fn a_word_wider_than_the_panel_is_broken_at_the_edge() {
        // Nothing is dropped, and the call returns: a word which cannot fit
        // on a line of its own would otherwise be moved to a new line for
        // ever.
        let wrapped = wrap("abcdefghij", 4);
        assert_eq!(wrapped, "abcd\n  ef\n  gh\n  ij");
        assert_eq!(wrapped.replace(['\n', ' '], ""), "abcdefghij", "{wrapped}");
    }

    #[test]
    fn a_word_which_fits_on_a_line_of_its_own_is_moved_rather_than_broken() {
        assert_eq!(wrap("ab cdefg", 7), "ab\n  cdefg");
    }

    #[test]
    fn wrapping_is_by_character_not_by_byte() {
        // Each of these characters takes two bytes, so counting bytes would
        // wrap them twice as early, and breaking a word would land in the
        // middle of one.
        assert_eq!(wrap("ααα βββ", 5), "ααα\n  βββ");
        assert_eq!(wrap("αβγδ", 3), "αβγ\n  δ");
    }

    #[test]
    fn no_line_comes_back_wider_than_the_panel() {
        // Over the text a user actually sees, at the widths a side panel
        // really takes -- a third of the screen, less its border and padding.
        let help = HelpSidebar::new().display();
        for width in [1, 2, 3, 4, 8, 20, 40] {
            for line in wrap(&help, width).lines() {
                assert!(
                    line.chars().count() <= usize::from(width),
                    "width {width}: {line:?}"
                );
            }
        }
    }

    #[test]
    fn a_panel_too_narrow_for_the_indent_wraps_without_one() {
        // The indent is two columns; at that width or less it would leave
        // nowhere to put a character, and each line would hold only the
        // indent.
        assert_eq!(wrap("abcd", 1), "a\nb\nc\nd");
        assert_eq!(wrap("abcd", 2), "ab\ncd");
        // The first width with room for the indent and a character after it.
        assert_eq!(wrap("abcd", 3), "abc\n  d");
    }

    #[test]
    fn a_panel_of_no_width_leaves_the_text_alone() {
        // There is nothing to draw into, and every rule about fitting words
        // into columns would divide up no columns at all.
        assert_eq!(wrap("one two", 0), "one two");
    }

    #[test]
    fn wrapping_keeps_the_lines_a_line_of_spaces_stands_for() {
        // Whitespace is what the wrapping breaks on, so a line of nothing
        // else has no words to rebuild from -- it still has to leave a line
        // behind, or everything under it moves up.
        assert_eq!(wrap("a\n      \nb", 3), "a\n\nb");
    }
}
