use std::{iter, ops::Range};

use crate::{
    UserError,
    cmd::{
        Command, Shorthand,
        args::{Atom, ParsedArg, ParsedArgKind},
        cmds::{COMMANDS, complete_command_name, scroll_page},
        lookup_cmd,
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Key, Session, SidebarController, SidebarOverflow, View},
};

impl Command {
    pub const fn help() -> Self {
        Command {
            name: "help",
            aliases: &["h"],
            help: "Display this help message, or detailed help for any command.

`COMMAND`: provide detailed help for the specified command.",
            signature: "help [COMMAND]",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: show_help,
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
    complete_command_name(index, arg, &[], false)
}

fn show_help(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    if let Some(extra) = args.get(1) {
        return Err(extra.unexpected());
    }
    let view = &mut session.view_state;
    let sidebar = match args.first() {
        Some(ParsedArg {
            kind: ParsedArgKind::Atom(Atom {
                text: n, position, ..
            }),
            ..
        }) => {
            // Found the way the command word of a line is, so what the
            // lookup says about the word -- the commands an ambiguous one
            // could be -- is moved along to where it was typed.
            let cmd = lookup_cmd(n).map_err(|e| e.shift(*position as usize))?;
            let mut text = format!("`{}`", cmd.name);
            let shorthands = shorthands(cmd);
            if !shorthands.is_empty() {
                text.push_str(&format!(" (`{}`)", shorthands.join("`, `")));
            }
            text.push_str(":\n\n> ");
            text.push_str(cmd.signature);
            if !cmd.aliases.is_empty() {
                text.push_str(&format!("\n\nAliases: `{}`", cmd.aliases.join("`, `")));
            }
            text.push_str("\n\n\n");
            text.push_str(cmd.help);
            // Not indented: the page is prose, and a continuation of it is
            // not set apart from the line it carries on.
            HelpSidebar {
                text,
                indent: 0,
                bold: Vec::new(),
            }
        }
        Some(a) => {
            return Err(a.error(format!("Expected command name: found {a}")));
        }
        None => {
            let (text, bold) = help_msg();
            HelpSidebar {
                text,
                indent: DESCRIPTION_COLUMN,
                bold,
            }
        }
    };
    view.show_sidebar(Box::new(sidebar));

    Ok(())
}

/// Lines of a text and the characters of each drawn in bold.
type Bold = Vec<(usize, Range<usize>)>;

/// The shortest prefix of `word` -- the command's name or one of its aliases
/// -- which runs `cmd`, if it is shorter than the name.
fn shortest_prefix(cmd: &Command, word: &'static str) -> Option<&'static str> {
    (1..=word.len())
        .map(|n| &word[..n])
        .find(|p| lookup_cmd(p).is_ok_and(|c| c.name == cmd.name))
        .filter(|p| p.len() < cmd.name.len())
}

/// The shortest words which run `cmd`, one for its name and each alias,
/// without repeats: `co` is short for both `columns` and `cols`.
fn shorthands(cmd: &Command) -> Vec<&'static str> {
    let mut result = Vec::new();
    for word in iter::once(cmd.name).chain(cmd.aliases.iter().copied()) {
        if let Some(p) = shortest_prefix(cmd, word)
            && !result.contains(&p)
        {
            result.push(p);
        }
    }
    result
}

/// The help as a page to read.
///
/// It does not take the focus as it opens -- most often it is being read to
/// find out what to type next, so the keys stay with the command input, and
/// the scroll keys reach it after a ctrl-tab. How far each of them moves it is
/// the view's to say: only the view knows how much of the text is on screen.
struct HelpSidebar {
    text: String,
    /// How far a wrapped line's continuations are indented.
    indent: usize,
    bold: Bold,
}

impl SidebarController for HelpSidebar {
    fn command(&self) -> &'static str {
        "help"
    }

    fn title(&self) -> String {
        "Help".to_owned()
    }

    fn display(&self) -> String {
        self.text.clone()
    }

    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Wrap {
            indent: self.indent,
        }
    }

    fn bold(&self) -> Bold {
        self.bold.clone()
    }

    fn on_press(&mut self, key: Key, _session: &mut Session, view: &dyn View) {
        scroll_page(key, view);
    }
}

/// How wide a command's name is padded to in the list of commands, so that
/// the descriptions after them line up.
const NAME_WIDTH: usize = 10;

/// The column the descriptions in the list of commands start at: the padded
/// name and the backticks around it. A description which wraps is indented to
/// here, so it carries on under itself rather than under the names.
const DESCRIPTION_COLUMN: usize = NAME_WIDTH + 2;

/// The help text and the parts of it in bold.
fn help_msg() -> (String, Bold) {
    let mut bold = Vec::new();
    let mut result = "Use `ctrl` + `tab` to cycle focus between panels (+ `shift` to cycle in reverse), or `f1` for the main panel, `f2` for the command panel, and `f3` for the side panel (if open).

Use `tab` for autocomplete.

Use `up`/`down` in the command panel to recall previous lines, and `shift` + `up`/`down` to browse history.

Use `up`/`down` in the main and side panels to scroll or move the selection; `page up`, `page down`, `home`, and `end` have the usual scrolling behavior. Use `left`/`right` in the main panel to scroll horizontally (`alt` + `left`/`right` in the spans view).

In the spans view, `left` and `right` are used to collapse or open sub-trees (through three possible states). Use with `shift` to apply the same state to all nested spans. `tab` opens the current span and every other span with the same name. `shift` + `tab` opens the current span, every span with the same name, and any nested spans.

In the navigation side panel, `left` and `right` are used to collapse or open sub-trees. `space` or `enter` toggles the currently selected item in the filter.

In the fields side panel, `left` and `right` are used to step out or in to a group.

`esc` closes the side panel.

Main panel shortcuts:

- `h`: show help.
- ```: search.
- `f`: show fields of selected span or event.
- `d`: show the detail of selected span or event.
- `s`: un-squash or re-squash a squashed span or event.

Commands:

".to_owned();
    for (c, line_break) in COMMANDS.iter().zip(&super::CMD_HELP_BREAKS) {
        if let Some(p) = shortest_prefix(c, c.name) {
            // After the backtick.
            bold.push((result.matches('\n').count(), 1..1 + p.len()));
        }
        result.push('`');
        result.push_str(c.name);
        result.push('`');
        if let Some(summary) = c.help.lines().next() {
            for _ in 0..NAME_WIDTH.saturating_sub(c.name.len()) {
                result.push(' ');
            }
            result.push_str(summary);
        }
        if *line_break {
            result.push('\n');
        }
        result.push('\n');
    }

    (result, bold)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::{
        Error,
        cmd::cmds::exec_args,
        session::{Scroll, ViewState},
    };

    /// A view which records what the side bar asks it to scroll, so that a
    /// controller can be pressed without a terminal.
    #[derive(Default)]
    struct Recorder(RefCell<Vec<Scroll>>);

    impl View for Recorder {
        fn invalidate(&self, _state: &ViewState) {}

        fn run(&mut self) -> Result<(), Error> {
            Ok(())
        }

        fn scroll_sidebar(&self, by: Scroll) {
            self.0.borrow_mut().push(by);
        }
    }

    /// Press a key on a help side bar, and give back what it asked the view
    /// for.
    fn press(key: Key) -> Vec<Scroll> {
        let mut session = exec_args(&Command::help(), "").unwrap();
        let view = Recorder::default();
        session.press(key, &view);

        view.0.into_inner()
    }

    #[test]
    fn a_word_which_names_no_command_is_pointed_at() {
        // `help` is handed the name as an argument rather than as the command
        // word, so the position is the argument's own.
        let Err(error) = exec_args(&Command::help(), "zzz") else {
            panic!("`zzz` names no command");
        };
        let UserError::InputError(e) = &error else {
            panic!("the word is in the line: {error:?}");
        };
        assert_eq!(e.span(), (0, 3));
        assert_eq!(error.message(), "no command matches `zzz`");
    }

    #[test]
    fn a_word_which_names_several_commands_lists_them() {
        // As the command word of a line does, so that `help hi` says which
        // commands `hi` could be rather than that it is none of them.
        let Err(UserError::InputError(e)) = exec_args(&Command::help(), " hi") else {
            panic!("`hi` is ambiguous");
        };
        assert_eq!(e.span(), (1, 2));
        assert_eq!(e.message(), "`hi` is ambiguous");
        assert_eq!(
            e.suggestion_line().as_deref(),
            Some("- could be any of: highlight, history")
        );
    }

    #[test]
    fn help_is_for_one_command() {
        let Err(UserError::InputError(error)) = exec_args(&Command::help(), "filter foo") else {
            panic!("`foo` is more than `help` takes");
        };
        assert_eq!(error.span(), (7, 3));
    }

    #[test]
    fn an_argument_completes_to_an_alias_as_well_as_to_a_name() {
        // `help` is given either, so both are words the argument could
        // become, and a word which starts an alias is finished as that alias
        // rather than as the name it reaches.
        let args = crate::cmd::args::parse_args("q").unwrap();
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, &[], 0, args.first()).suggestions(),
            ["quit "]
        );
        let args = crate::cmd::args::parse_args("e").unwrap();
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, &[], 0, args.first()).suggestions(),
            ["exit "]
        );
        // A word which starts both a name and that command's own alias is
        // offered once, as the name: `col` reaches `columns` whichever
        // spelling it is finished as, so two candidates would be a choice
        // between nothing.
        let args = crate::cmd::args::parse_args("col").unwrap();
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, &[], 0, args.first()).suggestions(),
            ["columns "]
        );
        // Every command when there is nothing to narrow them down, which is
        // the list `help ` on its own offers -- each under its name, by the
        // same rule: the empty word starts every alias as well.
        let all = complete_arg(&Model::new(), &InputSource::None, &[], 0, None);
        let all = all.suggestions();
        assert_eq!(all.len(), COMMANDS.len(), "{all:?}");
        assert!(all.contains(&"exit ".to_owned()), "{all:?}");
        assert!(all.contains(&"columns ".to_owned()), "{all:?}");
        // Only the first argument is completed: `help` takes one command,
        // and nothing to offer is `None` rather than an empty list.
        assert_eq!(
            complete_arg(&Model::new(), &InputSource::None, &[], 1, None),
            Completion::None
        );
    }

    #[test]
    fn the_keys_which_move_a_page_move_the_help_text() {
        assert_eq!(press(Key::Up), [Scroll::Up]);
        assert_eq!(press(Key::Down), [Scroll::Down]);
        assert_eq!(press(Key::PageUp), [Scroll::PageUp]);
        assert_eq!(press(Key::PageDown), [Scroll::PageDown]);
        assert_eq!(press(Key::Home), [Scroll::Home]);
        assert_eq!(press(Key::End), [Scroll::End]);
    }

    #[test]
    fn any_other_key_does_nothing_to_the_help_text() {
        // Typing is the command input's, not the help's: a letter pressed here
        // is neither scrolled by nor swallowed into the side bar.
        assert_eq!(press(Key::Char('j')), []);
        assert_eq!(press(Key::Enter), []);
    }

    #[test]
    fn a_wrapped_description_in_the_list_carries_on_under_itself() {
        // Under the names it would read as a command of its own.
        let view = exec_args(&Command::help(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        let summary = Command::filter().help.lines().next().unwrap();
        let text = sidebar.display();
        let line = text
            .lines()
            .find(|l| l.starts_with("`filter`"))
            .expect("`filter` is listed");
        assert_eq!(
            sidebar.overflow(),
            SidebarOverflow::Wrap {
                indent: line.find(summary).expect("the summary is on its line"),
            },
            "{line:?}"
        );
    }

    #[test]
    fn a_detailed_page_wraps_without_an_indent() {
        let view = exec_args(&Command::help(), "filter").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert_eq!(sidebar.overflow(), SidebarOverflow::Wrap { indent: 0 });
    }

    #[test]
    fn the_help_side_bar_leaves_the_keys_with_the_command_input() {
        // It is most often open to find out what to type next, so taking the
        // keys would put an esc between reading the help and using it.
        let view = exec_args(&Command::help(), "").unwrap().view_state;
        let sidebar = view.side_bar.as_ref().expect("the side bar it opens");
        assert!(!sidebar.takes_focus());
    }

    /// The first line of the detailed page for `name`.
    fn page_header(name: &str) -> String {
        let view = exec_args(&Command::help(), name).unwrap().view_state;
        let text = view.side_bar.expect("the side bar it opens").display();
        text.lines().next().unwrap().to_owned()
    }

    #[test]
    fn a_detailed_page_names_the_shortest_word_which_runs_the_command() {
        // `hi` is also the start of `highlight`.
        assert_eq!(page_header("history"), "`history` (`his`):");
        // An alias which is shorter than any prefix of the name.
        assert_eq!(page_header("help"), "`help` (`h`):");
    }

    #[test]
    fn a_detailed_page_names_a_shorthand_for_each_alias() {
        assert_eq!(page_header("exit"), "`exit` (`e`, `q`):");
        // `columns` and `cols` are both cut short to `co`, which is listed once.
        assert_eq!(page_header("columns"), "`columns` (`co`):");
    }

    #[test]
    fn a_detailed_page_lists_the_aliases_on_one_line_under_the_signature() {
        let view = exec_args(&Command::help(), "exit").unwrap().view_state;
        let text = view.side_bar.expect("the side bar it opens").display();
        let lines: Vec<_> = text.lines().filter(|l| !l.is_empty()).collect();
        assert!(lines[1].starts_with("> "));
        assert_eq!(lines[2], "Aliases: `quit`");
    }

    #[test]
    fn a_detailed_page_with_no_shorthand_has_no_brackets() {
        // `clear` only runs as the whole word.
        assert_eq!(page_header("clear"), "`clear`:");
    }

    #[test]
    fn the_list_of_commands_bolds_the_shortest_prefix_of_each_name() {
        let (text, bold) = help_msg();
        let bolded = |name: &str| {
            let line = text
                .lines()
                .position(|l| l.starts_with(&format!("`{name}`")))
                .expect("listed");
            bold.iter()
                .find(|(l, _)| *l == line)
                .map(|(_, r)| text.lines().nth(line).unwrap()[r.clone()].to_owned())
        };
        assert_eq!(bolded("history").as_deref(), Some("his"));
        // `h` runs `help` as an alias, and it is a prefix of the name too.
        assert_eq!(bolded("help").as_deref(), Some("h"));
        assert_eq!(bolded("clear"), None);
    }
}
