//! Breaking text into the lines a panel has room for.
//!
//! `Paragraph` can wrap on its own, but with nothing to say about how a
//! continuation line starts; a wrapped line here is indented so that it reads
//! as part of the line above.

use std::mem;

/// The indent on the continuation lines of a wrapped line, so that they read
/// as part of the line above rather than as another line of their own.
const INDENT: usize = 2;

/// Break `text` into lines of at most `width` columns, indenting the
/// continuations of any line which had to be split.
///
/// Widths are counted in characters, as the cursor placement in `draw_input`
/// counts them: one column per character, until wide characters are worth
/// handling.
pub(super) fn wrap(text: &str, width: u16) -> String {
    wrap_with(text, width, INDENT)
}

/// [`wrap`], with the continuations indented by `indent` columns: a side bar
/// can line them up with something in the line they carry on, or not indent
/// them at all.
pub(super) fn wrap_with(text: &str, width: u16, indent: usize) -> String {
    // Nothing fits in no columns at all, and every rule below would divide
    // that nothing up further.
    if width == 0 {
        return text.to_owned();
    }

    let mut lines = Vec::new();
    for line in text.split('\n') {
        wrap_line(line, usize::from(width), indent, &mut lines);
    }

    lines.join("\n")
}

/// Wrap one line, pushing the lines it becomes onto `out`.
fn wrap_line(line: &str, width: usize, indent: usize, out: &mut Vec<String>) {
    // A line which fits is passed on as it stands, with nothing to decide.
    if line.chars().count() <= width {
        out.push(line.to_owned());
        return;
    }

    // The indent has to leave room for a character after it, so a panel as
    // narrow as the indent goes without one.
    let indent = if width > indent { indent } else { 0 };

    let before = out.len();
    let mut current = String::new();
    let mut len = 0;
    // Whether `current` holds a word yet, which is what decides whether
    // starting a new line would make any progress.
    let mut started = false;

    for (spaces, word) in words(line) {
        // The whitespace in front of the word is put back with it rather than
        // stood in for by one space, so a run of them survives being wrapped
        // -- the help text lines things up with them. It goes only where the
        // word goes: whitespace broken across a line end would be invisible
        // padding at the end of one line and a stray indent on the next.
        let mut gap = spaces;
        let mut rest = word;
        while !rest.is_empty() {
            let gap_len = gap.chars().count();
            // Saturating because a line filled exactly to the width has room
            // for neither the gap nor the word after it; that is a full line,
            // not an error.
            let available = width.saturating_sub(len + gap_len);

            if rest.chars().count() <= available {
                current.push_str(gap);
                current.push_str(rest);
                len += gap_len + rest.chars().count();
                started = true;
                break;
            }

            // `available` is 0 here only when the gap fills the line by
            // itself, which leaves nothing of the word to put after it: the
            // gap is dropped by the break below rather than drawn as a line
            // of spaces, and the next time round there is room.
            if !started && available > 0 {
                // A word wider than the panel: broken at the edge, since
                // moving it to a line of its own would not make it fit there
                // either. The gap stays with it, this being the line it
                // starts on.
                current.push_str(gap);
                let taken: String = rest.chars().take(available).collect();
                rest = &rest[taken.len()..];
                current.push_str(&taken);
            }

            // Nothing to break when the line holds nothing yet -- a gap too
            // wide to keep would otherwise leave an empty line above the word
            // it was in front of.
            if !current.is_empty() {
                out.push(mem::take(&mut current));
            }
            current.extend(std::iter::repeat_n(' ', indent));
            len = indent;
            started = false;
            gap = "";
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

/// What is put on the end of a line which was cut short, in place of the
/// characters it lost.
const ELLIPSIS: &str = "...";

/// How much of a line which was cut short is dropped to make room for the
/// [`ELLIPSIS`]: one more character than the mark itself, so that the line
/// ends a column clear of the border.
const CUT: usize = 4;

/// Cut every line of `text` which is wider than `width` down to fit, ending it
/// with `...` where the rest of it was.
///
/// For a panel whose lines are a list rather than a page: a line wrapped onto
/// the next would read as an entry of its own. Counted in characters, as
/// [`wrap`] counts them.
pub(super) fn truncate(text: &str, width: u16) -> String {
    // Nothing fits in no columns at all, and a line cut to nothing would be
    // three dots which do not fit either.
    if width == 0 {
        return text.to_owned();
    }

    let width = usize::from(width);
    text.split('\n')
        .map(|line| {
            if line.chars().count() <= width {
                return line.to_owned();
            }
            // A panel too narrow for the mark itself keeps no characters of
            // the line: what is there to read is that something was cut.
            let mut cut: String = line.chars().take(width.saturating_sub(CUT)).collect();
            cut.push_str(ELLIPSIS);
            cut
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The words of a line, each with the whitespace which came before it.
///
/// Trailing whitespace is left out: it has no word to travel with, and it
/// would only pad the end of the last line.
fn words(line: &str) -> impl Iterator<Item = (&str, &str)> {
    let mut rest = line;
    std::iter::from_fn(move || {
        let word_start = rest.find(|c: char| !c.is_whitespace())?;
        let (spaces, tail) = rest.split_at(word_start);
        let word_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        let (word, next) = tail.split_at(word_end);
        rest = next;

        Some((spaces, word))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // Both lines keep their own spacing; the long one is broken earlier
        // than its words alone would ask for, since the run of spaces inside
        // it takes columns too.
        assert_eq!(
            wrap("a  b\nlong  line here", 9),
            "a  b\nlong\n  line\n  here"
        );
    }

    #[test]
    fn a_run_of_spaces_inside_a_wrapped_line_survives_it() {
        // The help text lines its grammar up with runs of spaces, so a line
        // rebuilt with one space per gap would come out crooked.
        assert_eq!(wrap("a    b c", 6), "a    b\n  c");
    }

    #[test]
    fn a_wrapped_line_keeps_the_indent_it_was_written_with() {
        // The spaces in front of the first word are part of the line, not a
        // gap between words: the help text indents its lists with them.
        assert_eq!(wrap("    x yyy", 6), "    x\n  yyy");
    }

    #[test]
    fn the_whitespace_a_line_is_broken_at_is_dropped() {
        // It would be invisible padding at the end of the line above, and the
        // line below opens with the indent instead.
        let wrapped = wrap("aaa    bbb", 8);
        assert_eq!(wrapped, "aaa\n  bbb");
        assert!(!wrapped.lines().any(|l| l.ends_with(' ')), "{wrapped:?}");
    }

    #[test]
    fn a_gap_with_no_room_for_a_word_after_it_is_dropped() {
        // A run of spaces as wide as the panel would be a line of nothing,
        // and the word it belongs in front of would still have to be broken.
        assert_eq!(wrap("     abc", 4), "  ab\n  c");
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
    fn the_continuations_take_the_indent_they_are_given() {
        // The help list lines them up with the descriptions, a column in from
        // the command names, and a page of help does not indent them at all.
        assert_eq!(wrap_with("`a` one two", 7, 4), "`a` one\n    two");
        assert_eq!(wrap_with("aaa bbb ccc", 7, 0), "aaa bbb\nccc");
    }

    #[test]
    fn an_indent_which_leaves_no_room_is_dropped() {
        // A wide indent meets a narrow panel sooner than the usual one does,
        // and the same rule holds: a character has to fit after it.
        assert_eq!(wrap_with("ab cde", 4, 4), "ab\ncde");
        assert_eq!(wrap_with("ab cde", 5, 4), "ab\n    c\n    d\n    e");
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

    #[test]
    fn a_line_which_fits_is_not_cut_short() {
        // Including one exactly as wide as the panel: there is nothing to
        // drop, so there is nothing to say was dropped.
        assert_eq!(truncate("one\ntwo", 10), "one\ntwo");
        assert_eq!(truncate("abcde", 5), "abcde");
    }

    #[test]
    fn a_line_which_is_too_wide_ends_in_a_mark_where_the_rest_was() {
        // Four characters short of the panel, so the mark leaves the last
        // column clear rather than running up against the border.
        assert_eq!(truncate("abcdefghij", 8), "abcd...");
        // One character over is still over.
        assert_eq!(truncate("abcdef", 5), "a...");
    }

    #[test]
    fn every_line_is_cut_on_its_own() {
        // A list is read a line at a time, so a long one must not take the
        // lines around it with it.
        assert_eq!(
            truncate("short\nabcdefghijkl\nshort", 8),
            "short\nabcd...\nshort"
        );
    }

    #[test]
    fn a_panel_too_narrow_for_the_mark_keeps_none_of_the_line() {
        // The mark is all there is room for, and it is what the user has to
        // see: the line does not end where it looks like it ends.
        assert_eq!(truncate("abcdef", 3), "...");
        assert_eq!(truncate("abcdef", 1), "...");
        // Except at no width at all, where the panel is drawing nothing and
        // the text is passed on untouched, as `wrap` passes it on.
        assert_eq!(truncate("abcdef", 0), "abcdef");
    }
}
