use std::{
    collections::{HashMap, hash_map::Entry},
    ops::Range,
};

use crate::{
    UserError,
    cmd::{
        Command,
        args::{ParsedArg, ParsedArgKind, shown},
        cmds::{TextSidebar, placeholder_arg},
    },
    data::model::Model,
    input::InputSource,
    session::{Completion, Session},
};

impl Command {
    pub const fn fields() -> Self {
        Command {
            name: "fields",
            aliases: &[],
            help: "List available custom fields.

by event: list the fields in groups, one for each set of fields some kind of event carries, under the messages of the events which carry it. Events with the same message and the same fields are one kind. `event` may be shortened to any prefix of it, but `by` may not, and neither may be quoted: `'by'` is a filter. It may come before or after the filter.

Each message gives its group an id, drawn in bold: its first four letters and digits, or fewer if something else comes first. An id more than one group has, and the id of a group of events with no message, is told apart by a number after it -- `foo.1`, `foo.2`, or `.1` for no message -- and shown whole, in brackets after the message. A group's messages with the same id are shown as the first of them, and `...` under it.

FILTER: list only the fields whose names contain this text. By event, a group whose messages contain it is listed with all its fields, and an id with a number -- `foo.2`, unquoted -- lists only the group it is the id of. `foo.0` lists every group with the id `foo`, numbered or not. Any other filter with a dot in it has to be quoted.

The displayed list of names are the legal inputs to the `field` helper, and by event, the ids are the legal inputs to the `group` helper: `foo` or `foo.2`, but not `foo.0`.
",
            signature: "fields [by event]? [FILTER]?",
            historic: false,
            state: None,
            shorthand: crate::cmd::Shorthand::default(),
            exec: fields,
            complete_arg,
        }
    }
}

/// The word which starts `by event`, which has to be typed whole, and can
/// only be followed by [`EVENT`]: quoted, it is a filter.
const BY: &str = "by";
/// The word after [`BY`], which any prefix of will do for.
const EVENT: &str = "event";

/// The name of an argument, or nothing but the shape of one: `event` after
/// `by`, if that is how the argument starts, and the placeholder for the
/// filter in an empty first place.
fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    match arg.map(|a| &a.kind) {
        Some(ParsedArgKind::Atom(a))
            if before.last().and_then(unquoted) == Some(BY)
                && !a.quoted
                && EVENT.starts_with(a.text.as_str()) =>
        {
            Completion::Suggestions(vec![format!("{EVENT} ")])
        }
        _ => placeholder_arg(index, arg, "<FILTER?>"),
    }
}

/// The text of an unquoted atom.
fn unquoted(arg: &ParsedArg) -> Option<&str> {
    match &arg.kind {
        ParsedArgKind::Atom(a) if !a.quoted => Some(a.text.as_str()),
        _ => None,
    }
}

/// Whether the arguments hold `by event`, and the filter, which may come on
/// either side of it.
fn parse_args(args: &[ParsedArg]) -> Result<(bool, Option<&ParsedArg>), UserError> {
    let mut by_event = false;
    let mut filter = None;
    let mut rest = args;

    while let [arg, tail @ ..] = rest {
        rest = tail;
        if unquoted(arg) == Some(BY) {
            // One argument too many, like a second filter -- rather than the
            // filter, which unquoted it never is.
            if by_event {
                return Err(arg.error(format!("Unexpected argument: {arg}")));
            }
            match tail {
                [event, tail @ ..] if unquoted(event).is_some_and(|w| EVENT.starts_with(w)) => {
                    by_event = true;
                    rest = tail;
                }
                [other, ..] => {
                    return Err(
                        other.error(format!("Expected `{EVENT}` after `{BY}`: found {other}"))
                    );
                }
                // Pointed at the `by`, since the word it wants was never
                // typed.
                [] => {
                    return Err(arg.error(format!(
                        "Expected `{EVENT}` after `{BY}`: found the end of the arguments"
                    )));
                }
            }
            continue;
        }

        match &arg.kind {
            ParsedArgKind::Atom(_) if filter.is_none() => filter = Some(arg),
            _ => return Err(arg.error(format!("Unexpected argument: {arg}"))),
        }
    }

    Ok((by_event, filter))
}

fn fields(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let model = &session.model;
    let view = &mut session.view_state;
    let (by_event, filter) = parse_args(&args)?;
    let filter = match filter {
        None => Filter::None,
        Some(arg) => Filter::read(arg, by_event)?,
    };

    let title = match (by_event, &filter) {
        (false, Filter::None) => "Fields".to_owned(),
        (true, Filter::None) => "Fields by event".to_owned(),
        (false, filter) => format!("Fields >> `{filter}`"),
        (true, Filter::Text(_)) => format!("Fields by event >> `{filter}`"),
        (true, Filter::Id(..)) => format!("Fields of `{filter}`"),
    };

    let (listed, bold) = match by_event {
        false => {
            let listed = matching(model.field_names(), filter.text())
                .map(shown)
                .collect::<Vec<_>>()
                .join("\n");
            (listed, Vec::new())
        }
        true => grouped(model, &filter),
    };

    let text = match (listed.is_empty(), by_event, &filter) {
        (false, ..) => listed,
        (true, _, Filter::None) => "No fields.".to_owned(),
        (true, false, filter) => format!("No fields containing `{filter}`."),
        (true, true, Filter::Text(_)) => format!("No fields or messages containing `{filter}`."),
        (true, true, Filter::Id(..)) => format!("No group of events with the id `{filter}`."),
    };

    let sidebar = TextSidebar::new("fields", title, text).with_bold(bold);
    // Further in than the fields under a label, so that the rest of a label
    // too long for one line does not read as one of them.
    let sidebar = match by_event {
        true => sidebar.with_indent(FIELD_INDENT.len() * 2),
        false => sidebar,
    };
    view.show_sidebar(Box::new(sidebar));

    Ok(())
}

/// What the fields listed are picked by.
enum Filter<'a> {
    None,
    /// The fields whose names hold this, and by event, the groups whose
    /// messages do too.
    Text(&'a str),
    /// The group with this id and number, or with `0`, every group with this
    /// id.
    Id(&'a str, usize),
}

impl<'a> Filter<'a> {
    /// The filter `arg`, which is an atom: quoted, text to look for, and
    /// unquoted, the same unless it has a dot in it -- which only an id with
    /// a number after it can have, and only by event.
    fn read(arg: &'a ParsedArg, by_event: bool) -> Result<Filter<'a>, UserError> {
        let ParsedArgKind::Atom(atom) = &arg.kind else {
            return Err(arg.error(format!("Unexpected argument: {arg}")));
        };
        if atom.quoted || !atom.text.contains('.') {
            return Ok(Filter::Text(&atom.text));
        }
        if !by_event {
            return Err(arg.error(format!(
                "A filter with a dot in it has to be quoted, unless it is the id of a group `{BY} {EVENT}` lists: found {arg}"
            )));
        }
        if let Some((id, n)) = atom.text.split_once('.')
            && id.chars().count() <= ID_WIDTH
            && id.chars().all(char::is_alphanumeric)
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
            && let Ok(n) = n.parse()
        {
            return Ok(Filter::Id(id, n));
        }
        Err(arg.error(format!(
            "Expected the id of a group and its number, like `foo.1`, or a quoted filter: found {arg}"
        )))
    }

    /// The text a field's name has to hold, which is nothing -- anything
    /// holds that -- unless it is text.
    fn text(&self) -> &'a str {
        match self {
            Filter::Text(text) => text,
            _ => "",
        }
    }
}

impl std::fmt::Display for Filter<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Filter::None => Ok(()),
            Filter::Text(text) => f.write_str(&shown(text)),
            Filter::Id(id, n) => write!(f, "{id}.{n}"),
        }
    }
}

/// What each field under a label is indented by.
const FIELD_INDENT: &str = "  ";

/// The field every event with a message carries it in, which the list leaves
/// out: it says nothing about which fields an event has.
const MESSAGE_FIELD: &str = "message";

/// The names out of `names` which hold `filter`, in the order they are given
/// in -- which is alphabetical, so the list reads the same however the events
/// arrived -- except [`MESSAGE_FIELD`].
fn matching<'a>(names: &'a [String], filter: &'a str) -> impl Iterator<Item = &'a str> {
    names
        .iter()
        .map(String::as_str)
        .filter(move |name| *name != MESSAGE_FIELD && name.contains(filter))
}

/// How many characters of a message a label shows. Enough to tell most
/// messages apart by, and short enough that the fields under them are what
/// the panel is taken up by.
const MESSAGE_WIDTH: usize = 24;

/// The most characters of a message its id is made of.
const ID_WIDTH: usize = 4;

/// What a label shows of `message`: its first [`MESSAGE_WIDTH`] characters,
/// and whether that was all of it.
fn cut(message: &str) -> (&str, bool) {
    match message.char_indices().nth(MESSAGE_WIDTH) {
        Some((at, _)) => (&message[..at], true),
        None => (message, false),
    }
}

/// A message as a label shows it: cut short, with `...` to say it was.
///
/// Cut before its escapes are written back, so that an escape is never cut in
/// half -- which leaves a message holding one a character or two wider.
fn label_line(message: &str) -> String {
    match cut(message) {
        (kept, true) => format!("{}...", shown(kept)),
        (kept, false) => shown(kept),
    }
}

/// The id a message gives its group: as many as [`ID_WIDTH`] of its first
/// characters, stopping at the first which is not a letter or a digit.
///
/// No message at all has the empty id, which a message starting with
/// something else has too: both are only ever told apart by their numbers.
fn id_of(message: Option<&str>) -> &str {
    let message = message.unwrap_or("");
    let end = message
        .char_indices()
        .take_while(|(_, c)| c.is_alphanumeric())
        .take(ID_WIDTH)
        .last()
        .map_or(0, |(at, c)| at + c.len_utf8());
    &message[..end]
}

/// A set of field names some kinds of event carry, and the messages of those
/// kinds, gathered by the id each gives the group.
struct Group<'a> {
    fields: &'a [String],
    aliases: Vec<Alias<'a>>,
}

/// One of the ids of a [`Group`], and the messages which give it that id.
struct Alias<'a> {
    id: &'a str,
    /// Which of the groups with this id it is, counted from one, when there
    /// is more than one of them -- or when the id is empty, which on its own
    /// is nothing to type.
    number: Option<usize>,
    /// In order, so the first is the one shown.
    messages: Vec<Option<&'a str>>,
}

impl Alias<'_> {
    /// The line of the label this alias shows, and the parts of it in bold:
    /// the id, or, when it is numbered, the id and its number in brackets
    /// after the message.
    fn line(&self) -> (String, Vec<Range<usize>>) {
        let label = match self.messages[0] {
            Some(message) => label_line(message),
            None => NO_MESSAGE.to_owned(),
        };
        match self.number {
            // The id is letters and digits at the front of the message, which
            // neither cutting it nor writing back its escapes changes.
            None => (label, std::iter::once(0..self.id.chars().count()).collect()),
            Some(number) => {
                let id = format!("{}.{number}", self.id);
                let at = label.chars().count() + 2;
                let bold = at..at + id.chars().count();
                (format!("{label} [{id}]"), std::iter::once(bold).collect())
            }
        }
    }
}

/// What labels the group of the events which have no message.
const NO_MESSAGE: &str = "<no message>";

/// The groups of `fields by event`: one for each set of field names some kind
/// of event carries, with the messages of the kinds which carry it.
///
/// Grouped by the fields rather than by the kind, so the kinds which carry the
/// same ones share a label instead of repeating the list. The groups are in
/// the order of the first message in each, which is alphabetical, and the
/// events with no message come after every message -- in their label, and as
/// a group of their own.
///
/// Numbered from every group rather than those a filter leaves, so that a
/// group's id is the same whatever is being looked for.
fn groups(model: &Model) -> Vec<Group<'_>> {
    let mut groups: Vec<(Vec<Option<&str>>, &[String])> = Vec::new();
    // Where each set of fields is in `groups`, so a model with a kind for
    // every event -- which a message with values formatted into it makes --
    // is grouped without comparing every kind with every group.
    let mut seen: HashMap<&[String], usize> = HashMap::new();
    // The model orders the kinds with no message first, so they are taken
    // last here rather than sorted there.
    let (unlabelled, labelled): (Vec<_>, Vec<_>) = model
        .event_kinds()
        .iter()
        .partition(|kind| kind.message.is_none());
    for kind in labelled.into_iter().chain(unlabelled) {
        let message = kind.message.as_deref();
        match seen.entry(&kind.fields) {
            Entry::Occupied(at) => groups[*at.get()].0.push(message),
            Entry::Vacant(at) => {
                at.insert(groups.len());
                groups.push((vec![message], &kind.fields));
            }
        }
    }

    let mut groups: Vec<Group> = groups
        .into_iter()
        .map(|(messages, fields)| {
            let mut aliases: Vec<Alias> = Vec::new();
            for message in messages {
                let id = id_of(message);
                match aliases.iter_mut().find(|alias| alias.id == id) {
                    Some(alias) => alias.messages.push(message),
                    None => aliases.push(Alias {
                        id,
                        number: None,
                        messages: vec![message],
                    }),
                }
            }
            Group { fields, aliases }
        })
        .collect();

    let mut shared: HashMap<&str, usize> = HashMap::new();
    for alias in groups.iter().flat_map(|group| &group.aliases) {
        *shared.entry(alias.id).or_default() += 1;
    }
    let mut numbers: HashMap<&str, usize> = HashMap::new();
    for alias in groups.iter_mut().flat_map(|group| &mut group.aliases) {
        if shared[alias.id] > 1 || alias.id.is_empty() {
            let number = numbers.entry(alias.id).or_default();
            *number += 1;
            alias.number = Some(*number);
        }
    }
    groups
}

/// The fields of the group `id` names, as `group(id)` reads it: `foo` for the
/// one group with that id, and `foo.2` for one of several.
///
/// Not `foo.0`, which to `fields by event` is every group with the id: a
/// group stands for the fields of one kind of event, and several kinds with
/// nothing in common but the start of a message are not one.
///
/// In alphabetical order, which is the order a group's fields are added to the
/// columns and sorted by in, and without [`MESSAGE_FIELD`], which `fields`
/// leaves out of every group too.
///
/// Read against the groups as they are now: the next events read may number
/// them differently, so a line naming one is read once, as it runs.
pub(super) fn group_fields<'a>(model: &'a Model, id: &str) -> Result<Vec<&'a str>, String> {
    let (name, number) = match id.split_once('.') {
        Some((name, n)) if !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) => {
            match n.parse::<usize>() {
                Ok(n) => (name, Some(n)),
                Err(_) => return Err(format!("no group of events with the id `{}`", shown(id))),
            }
        }
        Some(_) => {
            return Err(format!(
                "expected the id of a group, like `foo` or `foo.1`: found `{}`",
                shown(id)
            ));
        }
        None => (id, None),
    };

    let groups = groups(model);
    let named = |alias: &Alias| {
        alias.id == name
            && match number {
                None => alias.number.is_none(),
                Some(n) => alias.number == Some(n),
            }
    };
    let chosen: Vec<&Group> = groups
        .iter()
        .filter(|group| group.aliases.iter().any(named))
        .collect();

    if chosen.is_empty() {
        // An id more than one group has is only ever typed with a number, so
        // the numbers are what the user has to be told.
        let numbered: Vec<String> = groups
            .iter()
            .flat_map(|group| &group.aliases)
            .filter(|alias| number.is_none() && alias.id == name)
            .filter_map(|alias| Some(format!("`{name}.{}`", alias.number?)))
            .collect();
        return Err(match numbered.is_empty() {
            true => format!("no group of events with the id `{}`", shown(id)),
            false => format!(
                "more than one group has the id `{}`, so it needs a number: {}",
                shown(id),
                numbered.join(", ")
            ),
        });
    }

    let fields: std::collections::BTreeSet<&str> = chosen
        .iter()
        .flat_map(|group| matching(group.fields, ""))
        .collect();
    if fields.is_empty() {
        return Err(format!("the group `{}` has no fields", shown(id)));
    }
    Ok(fields.into_iter().collect())
}

/// Every id `group(id)` can be given, with its number when it has one, in the
/// order `fields by event` lists them in.
pub(super) fn group_ids(model: &Model) -> Vec<String> {
    groups(model)
        .iter()
        .flat_map(|group| &group.aliases)
        .map(|alias| match alias.number {
            Some(number) => format!("{}.{number}", alias.id),
            None => alias.id.to_owned(),
        })
        .collect()
}

/// The text of `fields by event`, and the parts of its lines in bold: for each
/// group `filter` leaves, a label of the group's messages, one to a line, and
/// the fields under it.
///
/// A group is left out when none of its fields hold a filter of text and its
/// label does not either; when its label does, all its fields are listed.
fn grouped(model: &Model, filter: &Filter) -> (String, Vec<(usize, Range<usize>)>) {
    let mut text = Vec::new();
    let mut bold = Vec::new();
    for group in groups(model) {
        // A group whose events carry nothing but a message has no fields to
        // list, but is still listed when it is looked for, by its label.
        let (listed, fields): (bool, Vec<&str>) = match filter {
            Filter::None => (true, matching(group.fields, "").collect()),
            Filter::Id(id, n) => {
                let listed = group
                    .aliases
                    .iter()
                    .any(|a| a.id == *id && (*n == 0 || a.number == Some(*n)));
                (listed, matching(group.fields, "").collect())
            }
            Filter::Text(filter) => {
                let labelled = group
                    .aliases
                    .iter()
                    .filter_map(|alias| alias.messages[0])
                    .any(|message| cut(message).0.contains(filter));
                match labelled {
                    true => (true, matching(group.fields, "").collect()),
                    false => {
                        let fields: Vec<&str> = matching(group.fields, filter).collect();
                        (!fields.is_empty(), fields)
                    }
                }
            }
        };
        if !listed {
            continue;
        }

        for alias in &group.aliases {
            let (line, parts) = alias.line();
            bold.extend(parts.into_iter().map(|part| (text.len(), part)));
            text.push(line);
            // The rest of the messages with this id say nothing the id does
            // not, however much else they differ by.
            if alias.messages.len() > 1 {
                text.push(format!("{FIELD_INDENT}..."));
            }
        }
        text.extend(fields.iter().map(|f| format!("{FIELD_INDENT}{}", shown(f))));
    }
    (text.join("\n"), bold)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{cmd::cmds::exec, input::InputSource};

    /// A model over three events carrying four fields between them, one of
    /// which two of them share.
    fn model() -> Model {
        Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"a","count":3,"route":"/api"}}"#,
            r#"{"level":"INFO","fields":{"message":"b","route":"/health"}}"#,
            r#"{"level":"INFO","fields":{"message":"c","elapsed_ms":1.5}}"#,
        ])
    }

    /// Run `fields` with `args` in a session which has read `model`.
    fn run(model: Model, args: &str) -> Result<Session, UserError> {
        let mut session = Session::new(InputSource::None, model, None);
        exec(&mut session, &Command::fields(), args)?;
        Ok(session)
    }

    /// The side bar a line puts up, as `(title, text)`.
    fn listed(model: Model, args: &str) -> (String, String) {
        let session = run(model, args).expect("`fields` ran");
        let sidebar = session
            .view_state
            .side_bar
            .expect("`fields` shows a side bar");
        (sidebar.title(), sidebar.display())
    }

    #[test]
    fn the_fields_are_listed_one_to_a_line_in_alphabetical_order() {
        // Alphabetical however the events arrived, and once each however many
        // events carry the same field.
        assert_eq!(
            listed(model(), ""),
            ("Fields".to_owned(), "count\nelapsed_ms\nroute".to_owned())
        );
    }

    #[test]
    fn the_message_is_not_listed_as_a_field() {
        // Not even looked for by name: every event with a message carries it,
        // so it tells no kind of event from another.
        assert_eq!(
            listed(model(), "message").1,
            "No fields containing `message`."
        );
        // Events which carry nothing else still make a group, with only its
        // label to show.
        let model = || {
            Model::from_lines([
                r#"{"level":"INFO","fields":{"message":"bare"}}"#,
                r#"{"level":"INFO","fields":{"message":"counted","count":1}}"#,
            ])
        };
        assert_eq!(listed(model(), "").1, "count");
        assert_eq!(listed(model(), "by event").1, "bare\ncounted\n  count");
        assert_eq!(listed(model(), "by event bar").1, "bare");
        assert_eq!(listed(model(), "by event bare.0").1, "bare");
    }

    #[test]
    fn a_model_with_no_fields_says_so_rather_than_showing_an_empty_panel() {
        // Which is what an input still starting up looks like, so it has to
        // read as an answer and not as a panel which failed to fill.
        assert_eq!(
            listed(Model::new(), ""),
            ("Fields".to_owned(), "No fields.".to_owned())
        );
        assert_eq!(
            listed(Model::new(), "oo"),
            (
                "Fields >> `oo`".to_owned(),
                "No fields containing `oo`.".to_owned()
            )
        );
    }

    #[test]
    fn an_argument_keeps_the_fields_whose_names_hold_it() {
        // Held anywhere in the name, not only at the front: the argument is
        // for finding a field whose name is half remembered.
        assert_eq!(
            listed(model(), "ut"),
            ("Fields >> `ut`".to_owned(), "route".to_owned())
        );
        assert_eq!(listed(model(), "e").1, "elapsed_ms\nroute".to_owned());
        // A name nothing holds is an answer of its own rather than an empty
        // panel.
        assert_eq!(
            listed(model(), "nonesuch").1,
            "No fields containing `nonesuch`."
        );
        // Quoting is how to ask about a name with a space in it, so the
        // quotes are all that is left of the quoting.
        assert_eq!(listed(model(), "'elapsed_ms'").1, "elapsed_ms");
    }

    #[test]
    fn a_filter_is_shown_with_its_escapes_written_back() {
        // The panel is a list with one field to a line, so a newline in the
        // filter would put a line in it which is not a field.
        assert_eq!(
            listed(model(), r"'a\nb'"),
            (
                r"Fields >> `a\nb`".to_owned(),
                r"No fields containing `a\nb`.".to_owned()
            )
        );
    }

    /// A model whose events are five kinds carrying three sets of fields: two
    /// events of one kind, a kind with another message and the same fields,
    /// a kind with the same message and other fields, and two events with no
    /// message at all -- one alone with its fields, and one sharing them.
    fn kinds() -> Model {
        Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"a","count":3,"route":"/api"}}"#,
            r#"{"level":"INFO","fields":{"message":"a","count":4,"route":"/x"}}"#,
            r#"{"level":"INFO","fields":{"message":"b","count":1,"route":"/y"}}"#,
            r#"{"level":"INFO","fields":{"message":"a","elapsed_ms":1.5}}"#,
            r#"{"level":"INFO","fields":{"count":1}}"#,
            r#"{"level":"INFO","fields":{"message":7,"elapsed_ms":2}}"#,
        ])
    }

    #[test]
    fn by_event_lists_the_fields_under_the_messages_of_the_events_carrying_them() {
        // `a` and `b` carry the same fields and share a label, a message to a
        // line; `a` with other fields is a kind of its own and has a group of
        // its own. The groups are in the order of their first message, and
        // the events with no message come after every one that has one --
        // in a label, and as a group. Two groups have the id `a` and two
        // have no message, so those are numbered.
        assert_eq!(
            listed(kinds(), "by event"),
            (
                "Fields by event".to_owned(),
                "a [a.1]\nb\n  count\n  route\na [a.2]\n<no message> [.1]\n  elapsed_ms\n<no message> [.2]\n  count"
                    .to_owned()
            )
        );
    }

    /// A model whose groups share ids: `foo` in two of them, and the empty
    /// id -- no message, or one which starts with something other than a
    /// letter or digit -- in two.
    fn ids() -> Model {
        Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"foo one","x":1}}"#,
            r#"{"level":"INFO","fields":{"message":"foodies","x":1}}"#,
            r#"{"level":"INFO","fields":{"message":"foo two","y":1}}"#,
            r#"{"level":"INFO","fields":{"message":"[tag] z","y":1}}"#,
            r#"{"level":"INFO","fields":{"z":1}}"#,
        ])
    }

    /// The parts of the text of the side bar a line puts up which are bold.
    fn bold(model: Model, args: &str) -> Vec<String> {
        let session = run(model, args).expect("`fields` ran");
        let sidebar = session
            .view_state
            .side_bar
            .expect("`fields` shows a side bar");
        let text = sidebar.display();
        let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
        sidebar
            .bold()
            .into_iter()
            .map(|(line, range)| lines[line][range].iter().collect())
            .collect()
    }

    #[test]
    fn an_id_is_the_letters_and_digits_a_message_starts_with_up_to_four() {
        for (message, id) in [
            (Some("foo"), "foo"),
            (Some("foodies"), "food"),
            (Some("foo bar"), "foo"),
            (Some("a1b2c3"), "a1b2"),
            // Counted in characters, not bytes.
            (Some("éèêëe"), "éèêë"),
            (Some("[tag] z"), ""),
            (Some(""), ""),
            (None, ""),
        ] {
            assert_eq!(id_of(message), id, "{message:?}");
        }
    }

    #[test]
    fn an_id_more_than_one_group_has_is_numbered_in_each() {
        // `[tag] z` sorts first, so its group comes first and takes the first
        // of the numbers; `food` is one group's alone, and left as it is.
        assert_eq!(
            listed(ids(), "by event").1,
            "[tag] z [.1]\nfoo two [foo.1]\n  y\nfoo one [foo.2]\nfoodies\n  x\n<no message> [.2]\n  z"
        );
        // A numbered id is bold in the brackets, number and all, and not in
        // the message; one with no number is bold where the message starts.
        assert_eq!(
            bold(ids(), "by event"),
            [".1", "foo.1", "foo.2", "food", ".2"]
        );
    }

    #[test]
    fn the_messages_of_a_group_with_the_same_id_are_shown_as_the_first() {
        // `foo~` has the id `foo` though it sorts after `foob`: the messages
        // are gathered by id, not by being next to each other.
        let model = Model::from_lines(
            ["foo", "foob", "foo~"]
                .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}"}}}}"#))
                .iter()
                .map(String::as_str),
        );
        assert_eq!(listed(model, "by event").1, "foo\n  ...\nfoob");
    }

    #[test]
    fn an_id_with_a_number_lists_the_group_it_is_the_id_of() {
        let groups = |args| listed(ids(), args).1;
        assert_eq!(listed(ids(), "by event foo.1").0, "Fields of `foo.1`");
        assert_eq!(
            groups("by event foo.1"),
            "[tag] z [.1]\nfoo two [foo.1]\n  y"
        );
        assert_eq!(groups(".2 by event"), "<no message> [.2]\n  z");
        // Naught is every group with the id, numbered or not.
        assert_eq!(
            groups("by event foo.0"),
            "[tag] z [.1]\nfoo two [foo.1]\n  y\nfoo one [foo.2]\nfoodies\n  x"
        );
        assert_eq!(groups("by event food.0"), "foo one [foo.2]\nfoodies\n  x");
        assert_eq!(
            groups("by event .0"),
            "[tag] z [.1]\nfoo two [foo.1]\n  y\n<no message> [.2]\n  z"
        );
        // An id which is not numbered has no group numbered one.
        assert_eq!(
            groups("by event food.1"),
            "No group of events with the id `food.1`."
        );
    }

    #[test]
    fn an_id_is_only_an_id_by_event_and_unquoted() {
        // Quoted, it is text to look for, which neither a field nor a label
        // holds.
        assert_eq!(
            listed(ids(), "by event 'foo.1'").1,
            "No fields or messages containing `foo.1`."
        );
        assert_eq!(listed(ids(), "'foo.1'").1, "No fields containing `foo.1`.");
    }

    #[test]
    fn a_dot_in_a_filter_which_is_no_id_has_to_be_quoted() {
        // Without `by event` there are no ids for it to be, so a dot is only
        // ever a mistake unquoted -- and quoted is how to look for a field
        // with one in its name.
        let Err(UserError::InputError(error)) = run(ids(), "http.method") else {
            panic!("`http.method` is unquoted");
        };
        assert_eq!(error.span(), (0, 11));
        assert!(error.to_string().contains("has to be quoted"), "{error}");
        assert!(run(ids(), "foo.1").is_err());
        // By event, what is not an id: too long, no number, or more after it.
        for filter in ["foods.1", "foo.", "foo.x", "foo.1.2", "f_o.1"] {
            let Err(error) = run(ids(), &format!("by event {filter}")) else {
                panic!("`{filter}` is no id");
            };
            assert!(error.to_string().contains("Expected the id"), "{error}");
        }
        assert_eq!(
            listed(ids(), "by event 'foods.1'").1,
            "No fields or messages containing `foods.1`."
        );
    }

    #[test]
    fn a_group_whose_label_holds_the_filter_is_listed_with_all_its_fields() {
        assert_eq!(
            listed(ids(), "by event one").1,
            "foo one [foo.2]\nfoodies\n  x"
        );
        // One group by its label, and one by a field.
        assert_eq!(
            listed(ids(), "by event z").1,
            "[tag] z [.1]\nfoo two [foo.1]\n  y\n<no message> [.2]\n  z"
        );
        // What the label shows, not the whole message.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"a message with values: 1234"}}"#,
        ]);
        assert_eq!(
            listed(model, "by event 1234").1,
            "No fields or messages containing `1234`."
        );
    }

    #[test]
    fn a_long_message_is_cut_short_in_a_label() {
        // Twenty-four characters are kept whole, and one more is cut.
        const EXACT: &str = "exactly twenty-four char";
        const LONGER: &str = "a message with values: 1234";
        let model = Model::from_lines([
            format!(r#"{{"level":"INFO","fields":{{"message":"{EXACT}"}}}}"#).as_str(),
            &format!(r#"{{"level":"INFO","fields":{{"message":"{LONGER}"}}}}"#),
        ]);
        assert_eq!(EXACT.chars().count(), 24);
        assert_eq!(
            listed(model, "by event").1,
            "a message with values: 1...\nexactly twenty-four char"
        );
        // Counted in characters, so a message is never cut in the middle of
        // one.
        let wide = "é".repeat(30);
        let model =
            Model::from_lines([
                format!(r#"{{"level":"INFO","fields":{{"message":"{wide}"}}}}"#).as_str(),
            ]);
        assert_eq!(
            listed(model, "by event").1,
            format!("{}...", "é".repeat(24))
        );
    }

    #[test]
    fn messages_which_are_the_same_once_cut_short_are_listed_once() {
        // What a message with a value formatted into it looks like: a kind
        // for every value, and the same id for all of them.
        let model = Model::from_lines(
            [
                "request handled",
                "handling request with id 1",
                "handling request with id 2",
            ]
            .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}"}}}}"#))
            .iter()
            .map(String::as_str),
        );
        assert_eq!(
            listed(model, "by event").1,
            "handling request with id...\n  ...\nrequest handled"
        );
    }

    #[test]
    fn by_event_takes_any_prefix_of_event_and_nothing_shorter_than_by() {
        for args in ["by e", "by ev", "by event"] {
            assert_eq!(listed(kinds(), args), listed(kinds(), "by event"), "{args}");
        }
        // A prefix of `by` is a filter, and the `event` after it one argument
        // too many.
        let Err(error) = run(kinds(), "b event") else {
            panic!("`b event` is no grouping");
        };
        assert_eq!(
            error.message(),
            "Unexpected argument: atomic argument: `event`"
        );
    }

    #[test]
    fn by_event_quoted_is_a_filter() {
        // Quoting is how to ask for the fields whose names hold `by`.
        assert_eq!(
            listed(kinds(), "'by'"),
            (
                "Fields >> `by`".to_owned(),
                "No fields containing `by`.".to_owned()
            )
        );
        let Err(error) = run(kinds(), "'by' event") else {
            panic!("`'by' event` is no grouping");
        };
        assert_eq!(
            error.message(),
            "Unexpected argument: atomic argument: `event`"
        );
        let Err(error) = run(kinds(), "by 'event'") else {
            panic!("`by 'event'` is no grouping");
        };
        assert_eq!(
            error.message(),
            "Expected `event` after `by`: found atomic argument: `event`"
        );
    }

    #[test]
    fn by_followed_by_anything_but_event_is_an_error() {
        let Err(error) = run(kinds(), "by message") else {
            panic!("`by message` is no grouping");
        };
        assert_eq!(
            error.message(),
            "Expected `event` after `by`: found atomic argument: `message`"
        );
        // Alone, too, before or after a filter: unquoted, it is only ever the
        // start of `by event`.
        for args in ["by", "ro by"] {
            let Err(error) = run(kinds(), args) else {
                panic!("`{args}` is no grouping");
            };
            assert_eq!(
                error.message(),
                "Expected `event` after `by`: found the end of the arguments",
                "{args}"
            );
        }
        // Pointed at the `by`, since the word it wants was never typed.
        let Err(UserError::InputError(error)) = run(kinds(), "ro by") else {
            panic!("`ro by` is no grouping");
        };
        assert_eq!(error.span(), (3, 2));
    }

    #[test]
    fn a_filter_leaves_out_the_groups_it_leaves_empty() {
        // The groups are still made from all of each kind's fields, so `a`
        // and `b` share a label though only one of their fields is shown.
        assert_eq!(
            listed(kinds(), "by event ro"),
            (
                "Fields by event >> `ro`".to_owned(),
                "a [a.1]\nb\n  route".to_owned()
            )
        );
        assert_eq!(
            listed(kinds(), "by event nonesuch").1,
            "No fields or messages containing `nonesuch`."
        );
    }

    #[test]
    fn the_filter_may_come_before_or_after_by_event() {
        assert_eq!(
            listed(kinds(), "ro by event"),
            listed(kinds(), "by event ro")
        );
        assert_eq!(listed(kinds(), "ro by e"), listed(kinds(), "by event ro"));
        // But there is still only one of each.
        for (args, extra) in [
            ("by event ro x", "x"),
            ("ro by event x", "x"),
            ("ro x by event", "x"),
            ("by event by event", "by"),
        ] {
            let Err(error) = run(kinds(), args) else {
                panic!("`{args}` is one argument too many");
            };
            assert_eq!(
                error.message(),
                format!("Unexpected argument: atomic argument: `{extra}`"),
                "{args}"
            );
        }
    }

    #[test]
    fn by_event_with_no_events_says_so() {
        assert_eq!(
            listed(Model::new(), "by event"),
            ("Fields by event".to_owned(), "No fields.".to_owned())
        );
    }

    #[test]
    fn a_label_shows_a_message_with_its_escapes_written_back() {
        // A newline in a message would put a line in the panel which is
        // neither a label nor a field.
        let model = Model::from_lines([r#"{"level":"INFO","fields":{"message":"a\nb"}}"#]);
        assert_eq!(listed(model, "by event").1, "a\\nb");
    }

    #[test]
    fn event_is_offered_after_the_first_argument() {
        // After `by` wherever it is, since the filter can come first.
        for line in ["by ev", "ro by ev"] {
            let args = crate::cmd::args::parse_args(line).unwrap();
            let (last, before) = args.split_last().unwrap();
            assert_eq!(
                complete_arg(
                    &model(),
                    &InputSource::None,
                    before,
                    before.len(),
                    Some(last)
                ),
                Completion::Suggestions(vec!["event ".to_owned()]),
                "{line}"
            );
        }
        assert_eq!(
            complete_arg(&model(), &InputSource::None, &[], 0, None),
            Completion::Placeholder("<FILTER?>".to_owned(), 9)
        );
    }

    #[test]
    fn anything_but_one_atom_is_an_error() {
        let Err(error) = run(model(), "(a b)") else {
            panic!("a group is no filter");
        };
        assert!(error.message().starts_with("Unexpected argument"));

        let Err(error) = run(model(), "a b") else {
            panic!("`fields` takes one filter");
        };
        assert_eq!(error.message(), "Unexpected argument: atomic argument: `b`");
    }

    #[test]
    fn a_group_id_is_read_into_the_fields_of_its_group() {
        let model = crate::cmd::cmds::grouped_model();
        let fields = |id| group_fields(&model, id);
        // Alphabetical, whatever order the log line wrote them in, and
        // without the message.
        assert_eq!(fields("load"), Ok(vec!["path", "size"]));
        assert_eq!(fields("foo.1"), Ok(vec!["x"]));
        assert_eq!(fields("foo.2"), Ok(vec!["a", "y"]));
        assert_eq!(fields(".1"), Ok(vec!["z"]));
    }

    #[test]
    fn a_group_id_which_names_no_fields_is_an_error() {
        let model = crate::cmd::cmds::grouped_model();
        let error = |id| group_fields(&model, id).unwrap_err();
        // An id two groups have names neither of them on its own, and what
        // the user needs is the numbers which would.
        assert_eq!(
            error("foo"),
            "more than one group has the id `foo`, so it needs a number: `foo.1`, `foo.2`"
        );
        // Every group with the id to `fields by event`, but not one group.
        assert_eq!(error("foo.0"), "no group of events with the id `foo.0`");
        assert_eq!(error("foo.3"), "no group of events with the id `foo.3`");
        assert_eq!(error("load.1"), "no group of events with the id `load.1`");
        assert_eq!(error("nope"), "no group of events with the id `nope`");
        // Listed by `fields by event`, but with nothing to add or compare.
        assert_eq!(error("bare"), "the group `bare` has no fields");
        assert_eq!(
            error("foo.x"),
            "expected the id of a group, like `foo` or `foo.1`: found `foo.x`"
        );
    }
}
