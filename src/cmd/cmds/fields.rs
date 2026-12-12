use std::{
    collections::{BTreeSet, HashMap, hash_map::Entry},
    ops::Range,
};

use crate::{
    UserError,
    cmd::{
        Column, Command, Shorthand,
        args::{ParsedArg, ParsedArgKind, shown},
        cmds::{complete_word, id_label, placeholder_arg, typed_word},
        filter_line,
        predicate::{Atom, Predicate},
    },
    data::model::Model,
    input::InputSource,
    session::{
        Breaks, Completion, CurrentSelection, History, Key, Scroll, Selection, Session,
        SidebarController, SidebarOverflow, State, View, joined, tree,
    },
};

impl Command {
    pub const fn fields() -> Self {
        Command {
            name: "fields",
            aliases: &[],
            help: "List available fields.

Fields are data attached to events and spans. Different spans or events are likely to have different fields. Fields can be used in most places that other columns can using `field(NAME)`.

With no arguments, this command lists the names of all available fields. Using a `by ...` argument groups the fields together.

`by event`: groups fields by the events which have those fields. Each group has an id that can be used with `group(ID)` in most places a column could; the id is highlighted. 
`by span`: groups fields by spans.
`by current`: shows the fields of the currently selected span or event. Shortcut: `f` in the spans view.

`FILTER`: list only the fields whose names contain this text. If there is a `by` clause then a group whose span or event contains the filter is shown with all its fields. A group id can be used as a filter to show that specific group of fields. It must be unquoted and contain a dot; use `.0` for ids without a dot.

Within the field listing panel, use `up` and `down` to move through the list, and `right` or `left` to move into or out of a group. Use `space` or `enter` to add or remove a field or group to the main filter, and `+` (or `=`) or `-` to show or hide a field (or group of fields) as columns.
",
            signature: "fields [by (event | span | current)] [FILTER]",
            historic: false,
            state: None,
            shorthand: Shorthand::Abbrev,
            exec: fields,
            complete_arg,
        }
    }
}

/// What `fields` lists the fields by.
#[derive(Debug, Clone, Copy, PartialEq)]
enum By {
    /// Nothing: every field, an event's or a span's, once each.
    All,
    Event,
    Span,
    /// The group of the span or event the spans view has selected.
    Current,
}

/// The word which starts `by event` or `by span`, which has to be typed
/// whole, and can only be followed by [`EVENT`] or [`SPAN`]: quoted, it is a
/// filter.
const BY: &str = "by";
/// The words after [`BY`], which any prefix of will do for.
const EVENT: &str = "event";
const SPAN: &str = "span";
const CURRENT: &str = "current";

/// Whether `word` is `whole` shortened, or in the plural: `by spans` reads
/// as naturally as `by span`.
fn spells(whole: &str, word: &str) -> bool {
    format!("{whole}s").starts_with(word)
}

/// What `word` after [`BY`] lists the fields by, if it is one of the words
/// which can go there.
fn by_word(word: &str) -> Option<By> {
    match word {
        _ if spells(EVENT, word) => Some(By::Event),
        _ if spells(SPAN, word) => Some(By::Span),
        _ if spells(CURRENT, word) => Some(By::Current),
        _ => None,
    }
}

/// The name of an argument, or nothing but the shape of one: `by` for a word
/// it starts, `event`, `span` or `current` after `by`, and the placeholder for
/// the filter in an empty first place.
fn complete_arg(
    _model: &Model,
    _input: &InputSource,
    before: &[ParsedArg],
    index: usize,
    arg: Option<&ParsedArg>,
) -> Completion {
    let typed = typed_word(arg);
    if before.last().and_then(ParsedArg::unquoted) == Some(BY) {
        return complete_word(typed, [EVENT, SPAN, CURRENT]);
    }
    // Only once a word is started: an empty place is the filter's, whose
    // placeholder says so.
    if arg.is_some()
        && !before.iter().any(|a| a.unquoted() == Some(BY))
        && let words @ Completion::Suggestions(_) = complete_word(typed, [BY])
    {
        return words;
    }
    placeholder_arg(index, arg, "<FILTER?>")
}

/// What the arguments list the fields by -- `by event` or `by span`, or
/// neither -- and the filter, which may come on either side of it.
fn parse_args(args: &[ParsedArg]) -> Result<(By, Option<&ParsedArg>), UserError> {
    let mut by = By::All;
    let mut filter = None;
    let mut rest = args;

    while let [arg, tail @ ..] = rest {
        rest = tail;
        if arg.unquoted() == Some(BY) {
            // One argument too many, like a second filter -- rather than the
            // filter, which unquoted it never is.
            if by != By::All {
                return Err(arg.unexpected());
            }
            match tail {
                [word, tail @ ..] if let Some(word) = word.unquoted().and_then(by_word) => {
                    by = word;
                    rest = tail;
                }
                [other, ..] => {
                    return Err(other.error(format!(
                        "Expected `{EVENT}`, `{SPAN}` or `{CURRENT}` after `{BY}`: found {other}"
                    )));
                }
                // Pointed at the `by`, since the word it wants was never
                // typed.
                [] => {
                    return Err(arg.error(format!(
                        "Expected `{EVENT}`, `{SPAN}` or `{CURRENT}` after `{BY}`: found the end of the arguments"
                    )));
                }
            }
            continue;
        }

        match &arg.kind {
            ParsedArgKind::Atom(_) if filter.is_none() => filter = Some(arg),
            _ => return Err(arg.unexpected()),
        }
    }

    Ok((by, filter))
}

fn fields(session: &mut Session, args: Vec<ParsedArg>) -> Result<(), UserError> {
    let (by, filter) = parse_args(&args)?;
    let filter = match filter {
        None => Filter::None,
        Some(arg) => Filter::read(arg, by)?,
    };
    let sidebar = FieldsSidebar::new(by, filter);
    session.view_state.show_sidebar(Box::new(sidebar));
    Ok(())
}

/// What the fields listed are picked by.
#[derive(Debug, Clone, PartialEq)]
enum Filter {
    None,
    /// The fields whose names hold this, and by event or by span, the groups
    /// whose messages or names do too.
    Text(String),
    /// The group with this id and number, or with `0`, every group with this
    /// id.
    Id(String, usize),
}

impl Filter {
    /// The filter `arg`, which is an atom: quoted, text to look for, and
    /// unquoted, the same unless it has a dot in it -- which only an id with
    /// a number after it can have, and only by event or by span.
    fn read(arg: &ParsedArg, by: By) -> Result<Filter, UserError> {
        let ParsedArgKind::Atom(atom) = &arg.kind else {
            return Err(arg.unexpected());
        };
        if atom.quoted || !atom.text.contains('.') {
            return Ok(Filter::Text(atom.text.clone()));
        }
        if by == By::All {
            return Err(arg.error(format!(
                "A filter with a dot in it has to be quoted, unless it is the id of a group `{BY} {EVENT}` or `{BY} {SPAN}` lists: found {arg}"
            )));
        }
        if let Some((id, n)) = atom.text.split_once('.')
            && id.chars().count() <= ID_WIDTH
            && id.chars().all(char::is_alphanumeric)
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
            && let Ok(n) = n.parse()
        {
            return Ok(Filter::Id(id.to_owned(), n));
        }
        Err(arg.error(format!(
            "Expected the id of a group and its number, like `foo.1`, or a quoted filter: found {arg}"
        )))
    }

    /// The text a field's name has to hold, which is nothing -- anything
    /// holds that -- unless it is text.
    fn text(&self) -> &str {
        match self {
            Filter::Text(text) => text,
            _ => "",
        }
    }
}

impl std::fmt::Display for Filter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Filter::None => Ok(()),
            Filter::Text(text) => f.write_str(&shown(text)),
            Filter::Id(id, n) => write!(f, "{id}.{n}"),
        }
    }
}

/// The side bar `fields` opens: a list of the fields, or by event or by span
/// of the groups and the fields under each, to pick from into the filter.
///
/// The list is taken from the model on every refresh rather than once as the
/// side bar opens, since the input can grow a new field under it.
struct FieldsSidebar {
    by: By,
    filter: Filter,
    /// By current, what the spans view has selected.
    current: Option<CurrentSelection>,
    listing: Listing,
    /// The fields in the filter on the screen, as of the last refresh; see
    /// [`filtered`].
    filtered: Vec<String>,
    /// Where the keys are.
    place: Place,
    /// The [`key`](Pickable::key)s of what `place` is on, the entry and the
    /// field inside it, so that the selection stays on them as the list
    /// changes under it.
    placed: Option<(Vec<String>, Option<Vec<String>>)>,
}

/// An entry of a [`Listing`], and by event or by span, one of the fields
/// inside it -- or the group itself, for `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Place {
    entry: usize,
    inside: Option<usize>,
}

impl FieldsSidebar {
    /// Empty until the refresh which follows the command that opened it.
    fn new(by: By, filter: Filter) -> FieldsSidebar {
        FieldsSidebar {
            listing: Listing::default(),
            by,
            filter,
            current: None,
            filtered: Vec::new(),
            place: Place::default(),
            placed: None,
        }
    }

    fn entry(&self, place: Place) -> Option<&Pickable> {
        let entry = self.listing.entries.get(place.entry)?;
        match place.inside {
            None => Some(entry),
            Some(i) => entry.inside.get(i),
        }
    }

    fn select(&mut self, place: Place, view: &dyn View) {
        self.place = place;
        self.placed = self.listing.entries.get(place.entry).map(|entry| {
            let inside = place.inside.and_then(|i| entry.inside.get(i));
            (entry.key.clone(), inside.map(|field| field.key.clone()))
        });
        view.set_sidebar_selection(self.entry(place).map(|entry| Selection {
            line: entry.line,
            columns: entry.columns.clone(),
        }));
    }

    /// Put the selection back on what it was on, after the list is taken
    /// again -- or, where that has gone, as near to where it was as the list
    /// now reaches.
    fn settle(&mut self, view: &dyn View) {
        let entries = &self.listing.entries;
        let place = self
            .placed
            .as_ref()
            .and_then(|(key, inside)| {
                let entry = entries.iter().position(|e| e.key == *key)?;
                // A field gone from under its group leaves the keys on the
                // group.
                let inside = inside
                    .as_ref()
                    .and_then(|key| entries[entry].inside.iter().position(|f| f.key == *key));
                Some(Place { entry, inside })
            })
            .unwrap_or(Place {
                entry: self.place.entry.min(entries.len().saturating_sub(1)),
                inside: None,
            });
        self.select(place, view);
    }

    /// Toggle the fields of the entry the keys are on in the filter.
    fn pick(&self, session: &mut Session, view: &dyn View) {
        let Some(entry) = self.entry(self.place) else {
            return;
        };
        // Toggled against the state on the screen, which is the one a line
        // runs from -- in the middle of a walk through the history too -- and
        // run as a line rather than set directly, so that it is a frame in
        // the history like any other filter, and saved.
        let line = filter_line(toggle(session.state.filter.clone(), &entry.fields));
        session.handle_input(&line, view);
    }

    /// Show or hide, by `sign`, the field the keys are on as a column, run as
    /// `columns` for the same reasons [`pick`](Self::pick) runs `filter`.
    ///
    /// A group's fields are set as the whole of the columns, since a group's
    /// id is not kept here and `columns` cannot name a group of spans at all.
    /// A group which would change nothing runs nothing.
    fn show_column(&self, sign: char, session: &mut Session, view: &dyn View) {
        let Some(entry) = self.entry(self.place) else {
            return;
        };
        let line = match &entry.fields[..] {
            [field] => format!("columns {sign}{}", Column::Field(field.clone())),
            fields => {
                let shown = &session.state.columns;
                let fields = fields.iter().map(|f| Column::Field(f.clone()));
                let columns: Vec<Column> = match sign {
                    '+' => shown
                        .iter()
                        .cloned()
                        .chain(fields.filter(|f| !shown.contains(f)))
                        .collect(),
                    _ => {
                        let fields: Vec<Column> = fields.collect();
                        shown
                            .iter()
                            .filter(|c| !fields.contains(c))
                            .cloned()
                            .collect()
                    }
                };
                if columns == *shown {
                    return;
                }
                format!("columns ({})", joined(&columns, ", "))
            }
        };
        session.handle_input(&line, view);
    }
}

impl SidebarController for FieldsSidebar {
    fn command(&self) -> &'static str {
        "fields"
    }

    fn title(&self) -> String {
        let name = match self.by {
            By::All => "Fields",
            By::Event => "Fields by event",
            By::Span => "Fields by span",
            By::Current => "Fields of selected",
        };
        match &self.filter {
            Filter::None => name.to_owned(),
            filter @ Filter::Text(_) => format!("{name} >> `{filter}`"),
            filter @ Filter::Id(..) => format!("Fields of `{filter}`"),
        }
    }

    fn display(&self) -> String {
        if !self.listing.lines.is_empty() {
            return self.listing.lines.join("\n");
        }
        if self.by == By::Current && self.current.is_none() {
            return "Nothing selected: select a span or an event in the spans view.".to_owned();
        }
        match (self.by, &self.filter) {
            (_, Filter::None) => "No fields.".to_owned(),
            (By::All | By::Current, filter) => format!("No fields containing `{filter}`."),
            (By::Event, filter @ Filter::Text(_)) => {
                format!("No fields or messages containing `{filter}`.")
            }
            (By::Event, filter @ Filter::Id(..)) => {
                format!("No group of events with the id `{filter}`.")
            }
            (By::Span, filter @ Filter::Text(_)) => {
                format!("No fields or spans containing `{filter}`.")
            }
            (By::Span, filter @ Filter::Id(..)) => {
                format!("No group of spans with the id `{filter}`.")
            }
        }
    }

    /// The marks are from the filter on the screen, rather than the newest
    /// one: in the middle of a walk through the history, the table is a
    /// frame's, and a pick is run from that frame's filter.
    fn refresh(
        &mut self,
        model: &Model,
        _history: &History,
        _newest: &State,
        shown: &State,
        view: &dyn View,
    ) {
        self.listing = listing(model, self.by, &self.filter, self.current);
        self.filtered = shown.filter.as_ref().map(filtered).unwrap_or_default();
        self.settle(view);
    }

    fn set_current(&mut self, current: Option<CurrentSelection>) -> bool {
        let changed = self.by == By::Current && self.current != current;
        self.current = current;
        changed
    }

    /// One field or label to a line, so a long one is cut short rather than
    /// wrapped into what would read as another -- except a label of several
    /// names, which is broken between them; see [`Listing::push_group`].
    fn overflow(&self) -> SidebarOverflow {
        SidebarOverflow::Truncate
    }

    /// A list to pick from, so the keys go to it as it opens.
    fn takes_focus(&self) -> bool {
        true
    }

    /// The line of every entry whose fields are all in the filter: a field,
    /// or a group's label.
    fn marked(&self) -> Vec<usize> {
        self.listing
            .entries
            .iter()
            .flat_map(|entry| std::iter::once(entry).chain(&entry.inside))
            .filter(|entry| entry.fields.iter().all(|f| self.filtered.contains(f)))
            .map(|entry| entry.line)
            .collect()
    }

    fn bold(&self) -> Vec<(usize, Range<usize>)> {
        self.listing.bold.clone()
    }

    fn breaks(&self) -> Vec<Breaks> {
        self.listing.breaks.clone()
    }

    fn on_press(&mut self, key: Key, session: &mut Session, view: &dyn View) {
        let Place { entry, inside } = self.place;
        let fields = self
            .listing
            .entries
            .get(entry)
            .map_or(0, |entry| entry.inside.len());
        let place = match (key, inside) {
            // Inside a group, round its fields rather than out of it: left is
            // the way out.
            (Key::Up, Some(i)) => Place {
                entry,
                inside: Some((i + fields - 1) % fields),
            },
            (Key::Down, Some(i)) => Place {
                entry,
                inside: Some((i + 1) % fields),
            },
            // Only a group has fields inside it, so without `by`
            // these do nothing.
            (Key::Right, None) if fields > 0 => Place {
                entry,
                inside: Some(0),
            },
            (Key::Left, Some(_)) => Place {
                entry,
                inside: None,
            },
            (Key::Enter | Key::Char(' '), _) => return self.pick(session, view),
            // `=` is `+` without the shift.
            (Key::Char('+' | '='), _) => return self.show_column('+', session, view),
            (Key::Char('-'), _) => return self.show_column('-', session, view),
            // Inside a group, within its fields, but stopping at either end
            // rather than wrapping round as up and down do. Otherwise from
            // entry to entry, as a tree does: by event, that is from group to
            // group, past the fields under each.
            (key, inside) => {
                let Some(by) = Scroll::from_key(key) else {
                    return;
                };
                let page = view.sidebar_height();
                let entries = &self.listing.entries;
                match inside {
                    Some(i) => Place {
                        entry,
                        inside: Some(by.step(i, fields, |i| entries[entry].inside[i].line, page)),
                    },
                    None => Place {
                        entry: by.step(entry, entries.len(), |e| entries[e].line, page),
                        inside: None,
                    },
                }
            }
        };
        self.select(place, view);
    }
}

/// The field `predicate` asks for the events carrying, if it is `field(name)`
/// and nothing else.
fn field_of(predicate: &Predicate) -> Option<String> {
    match predicate {
        Predicate::Atom(Atom::Column(Column::Field(name))) => Some(name.clone()),
        _ => None,
    }
}

/// The fields the filter holds the events to carrying one of; see
/// [`ReadValue`](crate::cmd::predicate::ReadValue). A disjunction of them is
/// also what `group(foo)` is read as.
fn filtered(filter: &Predicate) -> Vec<String> {
    filter.values(&field_of)
}

/// The filter with `fields` put into it, or taken out of it if every one of
/// them is there already -- for a field, whether it is, and for a group,
/// whether the whole of it is; see [`Predicate::toggle`].
fn toggle(filter: Option<Predicate>, fields: &[String]) -> Option<Predicate> {
    let fields: Vec<(String, Predicate)> = fields
        .iter()
        .map(|f| (f.clone(), Predicate::column(Column::Field(f.clone()))))
        .collect();
    Predicate::toggle(filter, &field_of, &fields, &|_| false)
}

/// What each field under a label is indented by.
const FIELD_INDENT: &str = "  ";

/// The field every event with a message carries it in, which the list leaves
/// out: it says nothing about which fields an event has.
const MESSAGE_FIELD: &str = "message";

/// The names out of `names` which hold `filter`, in the order they are given
/// in -- which is alphabetical, so the list reads the same however the events
/// arrived -- except [`MESSAGE_FIELD`].
fn holding<'a>(
    names: impl IntoIterator<Item = &'a str>,
    filter: &str,
) -> impl Iterator<Item = &'a str> {
    names
        .into_iter()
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
    fn line(&self) -> (String, Range<usize>) {
        let label = self.text();
        // The id is letters and digits at the front of the message, which
        // neither cutting it nor writing back its escapes changes.
        match self.number {
            None => id_label(label, self.id.to_owned(), true),
            Some(number) => id_label(label, format!("{}.{number}", self.id), false),
        }
    }

    /// The first message, as a label shows it.
    fn text(&self) -> String {
        match self.messages[0] {
            Some(message) => label_line(message),
            None => NO_MESSAGE.to_owned(),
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
/// Numbered from every group with fields rather than those a filter leaves, so
/// that a group's id is the same whatever is being looked for.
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
        .map(|(messages, fields)| Group {
            fields,
            aliases: aliases(messages),
        })
        .collect();
    number(
        groups
            .iter_mut()
            .filter(|group| has_fields(group.fields.iter().map(String::as_str)))
            .flat_map(|group| &mut group.aliases)
            .collect(),
    );
    groups
}

/// Whether a group carrying `fields` has any to pick. One with none takes no
/// id, and is listed only for the groups inside it to hang from.
fn has_fields<'a>(fields: impl IntoIterator<Item = &'a str>) -> bool {
    holding(fields, "").next().is_some()
}

/// The aliases of a group whose messages, or names, are `messages`: one for
/// each id they give it, in the order the first message giving each comes.
/// Not numbered yet; see [`number`].
fn aliases<'a>(messages: impl IntoIterator<Item = Option<&'a str>>) -> Vec<Alias<'a>> {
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
    aliases
}

/// Number every alias whose id another has too, or which is empty, counting
/// each id from one in the order the aliases are listed in.
fn number(mut aliases: Vec<&mut Alias>) {
    let mut shared: HashMap<&str, usize> = HashMap::new();
    for alias in &aliases {
        *shared.entry(alias.id).or_default() += 1;
    }
    let mut numbers: HashMap<&str, usize> = HashMap::new();
    for alias in &mut aliases {
        if shared[alias.id] > 1 || alias.id.is_empty() {
            let number = numbers.entry(alias.id).or_default();
            *number += 1;
            alias.number = Some(*number);
        }
    }
}

/// The fields of a group, out of all of them, `filter` lists, if it lists the
/// group for its own sake: all of them where the filter is an id one of its
/// `aliases` has, or text its label holds, and otherwise those whose names
/// hold the text.
fn kept<'a>(
    fields: impl IntoIterator<Item = &'a str> + Clone,
    aliases: &[Alias],
    filter: &Filter,
) -> Option<Vec<&'a str>> {
    let all = || holding(fields.clone(), "").collect();
    match filter {
        Filter::None => Some(all()),
        Filter::Id(id, n) => aliases
            .iter()
            .any(|a| a.id == id && (*n == 0 || a.number == Some(*n)))
            .then(all),
        Filter::Text(text) => {
            let labelled = aliases
                .iter()
                .filter_map(|alias| alias.messages[0])
                .any(|message| cut(message).0.contains(text.as_str()));
            if labelled {
                return Some(all());
            }
            let fields: Vec<&str> = holding(fields, text).collect();
            (!fields.is_empty()).then_some(fields)
        }
    }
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
        .flat_map(|group| holding(group.fields.iter().map(String::as_str), ""))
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
        .filter(|group| has_fields(group.fields.iter().map(String::as_str)))
        .flat_map(|group| &group.aliases)
        .map(|alias| match alias.number {
            Some(number) => format!("{}.{number}", alias.id),
            None => alias.id.to_owned(),
        })
        .collect()
}

/// The text of the side bar, the parts of its lines in bold, and what on it
/// can be picked.
#[derive(Debug, Default)]
struct Listing {
    lines: Vec<String>,
    bold: Vec<(usize, Range<usize>)>,
    breaks: Vec<Breaks>,
    entries: Vec<Pickable>,
}

/// Something in the side bar the keys can be on: a field, or by event or by
/// span a group.
#[derive(Debug)]
struct Pickable {
    /// What it is known by from one refresh to the next: a field's name, or
    /// every field of a group's events, message and all -- which is what
    /// makes it a group, where its id is only its place among the others --
    /// or by span, the fields of a group and of each group it is inside, a
    /// level to a string.
    key: Vec<String>,
    /// The line it is drawn on, and the columns of it the selection covers.
    line: usize,
    columns: Range<usize>,
    /// What picking it toggles in the filter: a field, or all of a group's.
    fields: Vec<String>,
    /// By event or by span, the fields listed under a group, which right moves
    /// into.
    inside: Vec<Pickable>,
}

impl Pickable {
    /// A field listed on `line`, `indent` columns in.
    fn field(line: usize, indent: usize, name: &str) -> Pickable {
        Pickable {
            key: vec![name.to_owned()],
            line,
            columns: indent..indent + shown(name).chars().count(),
            fields: vec![name.to_owned()],
            inside: Vec::new(),
        }
    }
}

impl Listing {
    /// Draw a group, picked by `key` and toggling `fields`: a label of its
    /// `aliases`, on one line which may be broken between them, and the
    /// `listed` fields under it. `fronts` is what goes in front of the label,
    /// in front of where it is broken, and in front of each field. A group
    /// with no fields is drawn with no ids, and cannot be picked.
    fn push_group<'a>(
        &mut self,
        fields: impl Iterator<Item = &'a str>,
        aliases: &[Alias],
        listed: &[&str],
        (first, rest, indent): (&str, &str, &str),
        key: Vec<String>,
    ) {
        let fields: Vec<String> = fields.map(str::to_owned).collect();
        let line = self.lines.len();
        let mut label = first.to_owned();
        let mut at = Vec::new();
        for (i, alias) in aliases.iter().enumerate() {
            if i > 0 {
                label.push_str(", ");
                at.push(label.chars().count());
            }
            if fields.is_empty() {
                label.push_str(&alias.text());
                continue;
            }
            let (text, bold) = alias.line();
            let start = label.chars().count();
            self.bold.push((line, start + bold.start..start + bold.end));
            label.push_str(&text);
        }
        let columns = first.chars().count()..label.chars().count();
        self.lines.push(label);
        if !at.is_empty() {
            self.breaks.push(Breaks {
                line,
                at,
                prefix: rest.to_owned(),
            });
        }

        let inside = listed
            .iter()
            .map(|field| {
                let pickable = Pickable::field(self.lines.len(), indent.chars().count(), field);
                self.lines.push(format!("{indent}{}", shown(field)));
                pickable
            })
            .collect();
        if !fields.is_empty() {
            self.entries.push(Pickable {
                key,
                line,
                columns,
                fields,
                inside,
            });
        }
    }
}

fn listing(model: &Model, by: By, filter: &Filter, current: Option<CurrentSelection>) -> Listing {
    match (by, current) {
        (By::All, _) => flat(model, filter),
        (By::Event, _) => grouped(groups(model), filter),
        (By::Span, _) => spanned(model, filter),
        (By::Current, None) => Listing::default(),
        // From a model since replaced by a shorter one: the view says what is
        // selected in this one once it has drawn it.
        (By::Current, Some(CurrentSelection::Event(id))) if id.index() >= model.event_count() => {
            Listing::default()
        }
        (By::Current, Some(CurrentSelection::Event(id))) => {
            let names = model.event_field_names(id);
            let message = model.event_message(id);
            let group = groups(model)
                .into_iter()
                .find(|g| g.fields.iter().eq(&names))
                .map(|g| Group {
                    aliases: alone(&g.aliases, message),
                    ..g
                });
            grouped(group, filter)
        }
        (By::Current, Some(CurrentSelection::Span(id))) => span_alone(model, filter, id.index()),
    }
}

/// The fields whose names hold the filter, one to a line: the events' and the
/// spans', and a name both carry once.
fn flat(model: &Model, filter: &Filter) -> Listing {
    let mut listing = Listing::default();
    let names: BTreeSet<&str> = model
        .field_names()
        .iter()
        .chain(model.span_field_names())
        .map(String::as_str)
        .collect();
    for name in holding(names, filter.text()) {
        listing
            .entries
            .push(Pickable::field(listing.lines.len(), 0, name));
        listing.lines.push(shown(name));
    }
    listing
}

/// The listing of `fields by event`: for each group `filter` leaves, a label
/// of the group's messages, and the fields under it.
///
/// A group is left out when it has no fields, or none of them hold a filter of
/// text and its label does not either; when its label does, all its fields
/// are listed. Picking a group picks all its fields, whether or not the filter
/// lists them.
fn grouped<'a>(groups: impl IntoIterator<Item = Group<'a>>, filter: &Filter) -> Listing {
    let mut listing = Listing::default();
    for group in groups {
        let names = group.fields.iter().map(String::as_str);
        let Some(fields) = kept(names, &group.aliases, filter).filter(|f| !f.is_empty()) else {
            continue;
        };

        listing.push_group(
            holding(group.fields.iter().map(String::as_str), ""),
            &group.aliases,
            &fields,
            ("", "", FIELD_INDENT),
            group.fields.to_vec(),
        );
    }
    listing
}

/// A group of `fields by span`: the spans in one group of the level above
/// -- or at the top of the tree -- which carry one set of field names, and
/// their names, gathered by the id each gives the group as a message does an
/// event's group.
///
/// Grouped by the fields rather than by the name, for the reason
/// [`groups`] gives, and the spans inside a group's spans are grouped as one
/// level under it, whichever of them they are inside.
struct SpanGroup<'a> {
    fields: Vec<&'a str>,
    aliases: Vec<Alias<'a>>,
    children: Vec<SpanGroup<'a>>,
    /// The spans in it, by index.
    members: Vec<usize>,
}

/// The groups of `fields by span`, as a tree: each level ordered by the first
/// name in each group, which is alphabetical, and groups with the same first
/// name in the order their first spans were seen.
///
/// Numbered as [`groups`] numbers the groups of events: across the whole
/// tree, in the order it is listed in, so that an id a span's name gives is
/// told apart from the same one anywhere else in it.
fn span_groups(model: &Model) -> Vec<SpanGroup<'_>> {
    let spans: Vec<(Option<usize>, &str, Vec<&str>)> = model.span_fields().collect();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); spans.len()];
    let mut roots = Vec::new();
    for (i, (parent, ..)) in spans.iter().enumerate() {
        match parent {
            Some(parent) => children[*parent].push(i),
            None => roots.push(i),
        }
    }

    let mut groups = gather(&spans, &children, roots);
    number(every_alias(&mut groups));
    groups
}

/// The groups of the spans at `members`, a level of the tree, and of the
/// spans inside them under each.
fn gather<'a>(
    spans: &[(Option<usize>, &'a str, Vec<&'a str>)],
    children: &[Vec<usize>],
    members: Vec<usize>,
) -> Vec<SpanGroup<'a>> {
    // The fields of each group, its names, and its spans.
    let mut groups: Vec<(&[&str], BTreeSet<&str>, Vec<usize>)> = Vec::new();
    let mut seen: HashMap<&[&str], usize> = HashMap::new();
    for i in members {
        let (_, name, fields) = &spans[i];
        let at = *seen.entry(fields).or_insert_with(|| {
            groups.push((fields, BTreeSet::new(), Vec::new()));
            groups.len() - 1
        });
        groups[at].1.insert(name);
        groups[at].2.push(i);
    }
    // Stable, so groups with the same first name stay in the order their
    // first spans were seen in.
    groups.sort_by_key(|(_, names, _)| names.first().copied());

    groups
        .into_iter()
        .map(|(fields, names, members)| {
            let inside = members.iter().flat_map(|&i| children[i].iter().copied());
            SpanGroup {
                fields: fields.to_vec(),
                aliases: aliases(names.into_iter().map(Some)),
                children: gather(spans, children, inside.collect()),
                members,
            }
        })
        .collect()
}

/// Every alias of every group with fields in the tree, in the order the tree
/// is listed in.
fn every_alias<'b, 'a>(groups: &'b mut [SpanGroup<'a>]) -> Vec<&'b mut Alias<'a>> {
    let mut aliases = Vec::new();
    for group in groups {
        if has_fields(group.fields.iter().copied()) {
            aliases.extend(&mut group.aliases);
        }
        aliases.extend(every_alias(&mut group.children));
    }
    aliases
}

/// The listing of `fields by span`: each group the filter leaves, drawn in a
/// tree with a label of its spans' names, and its fields under
/// it.
///
/// A group is left out as [`grouped`] leaves one out, except that the groups
/// it is inside are listed too, for it to hang from, with none of their fields
/// -- none of which hold the filter, or they would be listed for themselves.
/// Picking a group picks all its fields, whether or not the filter lists
/// them.
fn spanned(model: &Model, filter: &Filter) -> Listing {
    let mut listing = Listing::default();
    let groups = span_groups(model);
    for group in groups.iter().filter_map(|g| drawn(g, filter)) {
        draw(&mut listing, &group, "", "", false, &[]);
    }
    listing
}

/// The group of the span at `index` as `fields by span` draws it, but alone:
/// none of the groups it is inside, nor those inside it, and labelled by the
/// span's name only.
fn span_alone(model: &Model, filter: &Filter, index: usize) -> Listing {
    fn find<'g, 'a>(groups: &'g [SpanGroup<'a>], index: usize) -> Option<&'g SpanGroup<'a>> {
        groups.iter().find_map(|g| {
            if g.members.contains(&index) {
                Some(g)
            } else {
                find(&g.children, index)
            }
        })
    }

    let mut listing = Listing::default();
    let groups = span_groups(model);
    let name = model.span_fields().nth(index).map(|(_, name, _)| name);
    if let Some(found) = find(&groups, index) {
        let group = SpanGroup {
            fields: found.fields.clone(),
            aliases: alone(&found.aliases, name),
            children: Vec::new(),
            members: Vec::new(),
        };
        if let Some(listed) = span_kept(&group, filter) {
            let drawn = Drawn {
                group: &group,
                listed,
                inside: Vec::new(),
            };
            draw(&mut listing, &drawn, "", "", false, &[]);
        }
    }
    listing
}

/// The alias of `aliases` which `message`, or a span's name, gives its group,
/// labelled by that message alone rather than by the others which share its
/// fields: by current, only the one selected is of interest.
fn alone<'a>(aliases: &[Alias<'a>], message: Option<&'a str>) -> Vec<Alias<'a>> {
    aliases
        .iter()
        .filter(|a| a.messages.contains(&message))
        .map(|a| Alias {
            id: a.id,
            number: a.number,
            messages: vec![message],
        })
        .collect()
}

/// The fields of `group` the filter lists, if it lists the group for its own
/// sake rather than only for the groups inside it to hang from, which a group
/// with no fields is only ever listed for; see [`kept`].
fn span_kept<'a>(group: &SpanGroup<'a>, filter: &Filter) -> Option<Vec<&'a str>> {
    kept(group.fields.iter().copied(), &group.aliases, filter).filter(|f| !f.is_empty())
}

/// A group the filter lists, or lists a group inside: the fields it lists for
/// the group's own sake, and the groups inside it which are drawn.
struct Drawn<'g, 'a> {
    group: &'g SpanGroup<'a>,
    listed: Vec<&'a str>,
    inside: Vec<Drawn<'g, 'a>>,
}

/// `group` as it is drawn, or `None` if the filter leaves nothing of it.
fn drawn<'g, 'a>(group: &'g SpanGroup<'a>, filter: &Filter) -> Option<Drawn<'g, 'a>> {
    let listed = span_kept(group, filter);
    let inside: Vec<Drawn> = group
        .children
        .iter()
        .filter_map(|g| drawn(g, filter))
        .collect();
    (listed.is_some() || !inside.is_empty()).then(|| Drawn {
        group,
        listed: listed.unwrap_or_default(),
        inside,
    })
}

/// Draw `group` into the listing, and the groups inside it: `branch` in front of its first line, and `above`
/// in front of the rest, which is the tree from the levels above carried on
/// down past it. `last` says whether it is the last drawn at its level.
/// `key` is the fields of the groups it is inside, which are part of what
/// makes it the group it is.
fn draw(
    listing: &mut Listing,
    drawn: &Drawn,
    above: &str,
    branch: &str,
    last: bool,
    key: &[String],
) {
    let Drawn {
        group,
        listed,
        inside,
    } = drawn;
    // The tree carried on down past the group, so that its fields and the
    // rest of its label read as its own rather than as the start of the next
    // one: a line down the side of each level with more below it.
    let below = match branch {
        "" => above.to_owned(),
        _ => format!("{above}{}", tree::rail(last)),
    };
    // And down from the group itself to the groups inside it, past its
    // fields.
    let rail = tree::rail(inside.is_empty());

    let mut key = key.to_vec();
    // Fields hold no newline once written back, so one tells the levels
    // apart.
    key.push(
        group
            .fields
            .iter()
            .map(|f| shown(f))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    listing.push_group(
        holding(group.fields.iter().copied(), ""),
        &group.aliases,
        listed,
        (
            &format!("{above}{branch}"),
            &below,
            &format!("{below}{rail}"),
        ),
        key.clone(),
    );

    for (i, child) in inside.iter().enumerate() {
        let last = i + 1 == inside.len();
        draw(listing, child, &below, tree::branch(last), last, &key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cmd::cmds::{exec, grouped_model},
        data::model::{EventId, SpanId},
        input::InputSource,
        session::Blind,
    };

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
        // Events which carry nothing else make no group: there would be
        // nothing in it to pick.
        let model = || {
            Model::from_lines([
                r#"{"level":"INFO","fields":{"message":"bare"}}"#,
                r#"{"level":"INFO","fields":{"message":"counted","count":1}}"#,
            ])
        };
        assert_eq!(listed(model(), "").1, "count");
        assert_eq!(listed(model(), "by event").1, "counted\n  count");
        assert_eq!(
            listed(model(), "by event bar").1,
            "No fields or messages containing `bar`."
        );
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
                "a [a.1], b\n  count\n  route\na [a.2], <no message> [.1]\n  elapsed_ms\n<no message> [.2]\n  count"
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
            "[tag] z [.1], foo two [foo.1]\n  y\nfoo one [foo.2], foodies\n  x\n<no message> [.2]\n  z"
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
                .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}","x":1}}}}"#))
                .iter()
                .map(String::as_str),
        );
        assert_eq!(listed(model, "by event").1, "foo, foob\n  x");
    }

    #[test]
    fn an_id_with_a_number_lists_the_group_it_is_the_id_of() {
        let groups = |args| listed(ids(), args).1;
        assert_eq!(listed(ids(), "by event foo.1").0, "Fields of `foo.1`");
        assert_eq!(
            groups("by event foo.1"),
            "[tag] z [.1], foo two [foo.1]\n  y"
        );
        assert_eq!(groups(".2 by event"), "<no message> [.2]\n  z");
        // Naught is every group with the id, numbered or not.
        assert_eq!(
            groups("by event foo.0"),
            "[tag] z [.1], foo two [foo.1]\n  y\nfoo one [foo.2], foodies\n  x"
        );
        assert_eq!(groups("by event food.0"), "foo one [foo.2], foodies\n  x");
        assert_eq!(
            groups("by event .0"),
            "[tag] z [.1], foo two [foo.1]\n  y\n<no message> [.2]\n  z"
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
            "foo one [foo.2], foodies\n  x"
        );
        // One group by its label, and one by a field.
        assert_eq!(
            listed(ids(), "by event z").1,
            "[tag] z [.1], foo two [foo.1]\n  y\n<no message> [.2]\n  z"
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
            format!(r#"{{"level":"INFO","fields":{{"message":"{EXACT}","x":1}}}}"#).as_str(),
            &format!(r#"{{"level":"INFO","fields":{{"message":"{LONGER}","x":1}}}}"#),
        ]);
        assert_eq!(EXACT.chars().count(), 24);
        assert_eq!(
            listed(model, "by event").1,
            "a message with values: 1..., exactly twenty-four char\n  x"
        );
        // Counted in characters, so a message is never cut in the middle of
        // one.
        let wide = "é".repeat(30);
        let model = Model::from_lines([format!(
            r#"{{"level":"INFO","fields":{{"message":"{wide}","x":1}}}}"#
        )
        .as_str()]);
        assert_eq!(
            listed(model, "by event").1,
            format!("{}...\n  x", "é".repeat(24))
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
            .map(|m| format!(r#"{{"level":"INFO","fields":{{"message":"{m}","x":1}}}}"#))
            .iter()
            .map(String::as_str),
        );
        assert_eq!(
            listed(model, "by event").1,
            "handling request with id..., request handled\n  x"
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
            "Expected `event`, `span` or `current` after `by`: found atomic argument: `event`"
        );
    }

    #[test]
    fn by_followed_by_anything_but_event_or_span_is_an_error() {
        let Err(error) = run(kinds(), "by message") else {
            panic!("`by message` is no grouping");
        };
        assert_eq!(
            error.message(),
            "Expected `event`, `span` or `current` after `by`: found atomic argument: `message`"
        );
        // Alone, too, before or after a filter: unquoted, it is only ever the
        // start of `by event`.
        for args in ["by", "ro by"] {
            let Err(error) = run(kinds(), args) else {
                panic!("`{args}` is no grouping");
            };
            assert_eq!(
                error.message(),
                "Expected `event`, `span` or `current` after `by`: found the end of the arguments",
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
                "a [a.1], b\n  route".to_owned()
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
        let model = Model::from_lines([r#"{"level":"INFO","fields":{"message":"a\nb","x":1}}"#]);
        assert_eq!(listed(model, "by event").1, "a\\nb\n  x");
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

    /// A session which has run `line` over `model`, and the view it ran in,
    /// which holds the selection.
    fn opened(model: Model, line: &str) -> (Session, Blind) {
        let mut session = Session::new(InputSource::None, model, None);
        let view = Blind::default();
        session.handle_input(line, &view);
        (session, view)
    }

    fn press(session: &mut Session, view: &Blind, keys: &[Key]) {
        for key in keys {
            session.press(*key, view);
        }
    }

    /// The text the selection covers.
    fn selected(session: &Session, view: &Blind) -> String {
        let selection = view.0.borrow().clone().expect("a selection");
        let text = session.sidebar_text();
        let line = text.lines().nth(selection.line).unwrap();
        line.chars()
            .skip(selection.columns.start)
            .take(selection.columns.len())
            .collect()
    }

    /// The filter set, written back out as a line.
    fn filter(session: &Session) -> String {
        session
            .state
            .filter
            .as_ref()
            .map_or(String::new(), ToString::to_string)
    }

    /// The lines drawn marked, as they are drawn.
    fn marked(session: &Session) -> Vec<String> {
        let text = session.sidebar_text();
        let lines: Vec<&str> = text.lines().collect();
        session
            .view_state()
            .side_bar
            .as_ref()
            .unwrap()
            .marked()
            .into_iter()
            .map(|i| lines[i].to_owned())
            .collect()
    }

    #[test]
    fn up_and_down_move_through_the_fields_and_stop_at_either_end() {
        let (mut session, view) = opened(model(), "fields");
        assert_eq!(selected(&session, &view), "count");
        press(&mut session, &view, &[Key::Up]);
        assert_eq!(selected(&session, &view), "count");
        press(&mut session, &view, &[Key::Down, Key::Down]);
        assert_eq!(selected(&session, &view), "route");
        press(&mut session, &view, &[Key::Down]);
        assert_eq!(selected(&session, &view), "route");
        // With no groups there is nothing to go into or out of.
        press(&mut session, &view, &[Key::Left]);
        assert_eq!(selected(&session, &view), "route");
        press(&mut session, &view, &[Key::Right]);
        assert_eq!(selected(&session, &view), "route");
    }

    #[test]
    fn the_list_takes_the_keys_as_it_opens_and_is_cut_short_rather_than_wrapped() {
        // Wrapped, the selection and the marks, which count the lines as
        // written, would land on the wrong ones.
        let (session, _) = opened(model(), "fields by event");
        let sidebar = session.view_state().side_bar.as_ref().unwrap();
        assert!(sidebar.takes_focus());
        assert_eq!(sidebar.overflow(), SidebarOverflow::Truncate);
    }

    #[test]
    fn picking_a_field_toggles_it_in_the_filter() {
        let (mut session, view) = opened(model(), "fields");
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(filter(&session), "field(count)");
        assert_eq!(marked(&session), ["count"]);
        // ORed with the fields already in it, and space does what enter does.
        press(&mut session, &view, &[Key::Down, Key::Char(' ')]);
        assert_eq!(filter(&session), "field(count) | field(elapsed_ms)");
        assert_eq!(marked(&session), ["count", "elapsed_ms"]);
        // And the selection stays where it was, though the list was taken
        // again.
        assert_eq!(selected(&session, &view), "elapsed_ms");
        press(&mut session, &view, &[Key::Up, Key::Enter]);
        assert_eq!(filter(&session), "field(elapsed_ms)");
        press(&mut session, &view, &[Key::Down, Key::Enter]);
        assert_eq!(filter(&session), "");
        assert!(marked(&session).is_empty());
    }

    #[test]
    fn plus_and_minus_show_and_hide_the_selected_field_as_a_column() {
        let (mut session, view) = opened(model(), "fields");
        let columns = State::default().columns;
        press(&mut session, &view, &[Key::Char('+')]);
        let count = Column::Field("count".to_owned());
        assert_eq!(session.state.columns, [&columns[..], &[count]].concat());
        let history = session.history();
        assert_eq!(
            history.input_into(history.entry_count()),
            "columns +field(count)"
        );
        // Hiding one which is not shown is the same mistake as typing it,
        // and leaves the columns alone.
        press(&mut session, &view, &[Key::Down, Key::Char('-')]);
        assert_eq!(session.state.columns.len(), columns.len() + 1);
        press(&mut session, &view, &[Key::Up, Key::Char('-')]);
        assert_eq!(session.state.columns, columns);
        press(&mut session, &view, &[Key::Char('=')]);
        assert_eq!(session.state.columns.len(), columns.len() + 1);
    }

    #[test]
    fn plus_and_minus_on_a_group_show_and_hide_all_its_fields_as_columns() {
        let (mut session, view) = opened(model(), "fields by event");
        let columns = State::default().columns;
        let field = |name: &str| Column::Field(name.to_owned());
        // `count` already shown is left where it is rather than added twice.
        session.handle_input("columns +field(count)", &view);
        press(&mut session, &view, &[Key::Char('+')]);
        assert_eq!(
            session.state.columns,
            [&columns[..], &[field("count"), field("route")]].concat()
        );
        // One line, so one frame in the history.
        let history = session.history();
        assert!(
            history
                .input_into(history.entry_count())
                .starts_with("columns (")
        );
        // A group none of whose fields are missing changes nothing, and runs
        // nothing, rather than putting a frame in the history which does
        // nothing.
        let frames = session.history().entry_count();
        press(&mut session, &view, &[Key::Char('+')]);
        assert_eq!(session.history().entry_count(), frames);
        // Minus hides only the fields shown, leaving the rest of the columns.
        session.handle_input("columns +field(elapsed_ms)", &view);
        press(&mut session, &view, &[Key::Char('-')]);
        assert_eq!(
            session.state.columns,
            [&columns[..], &[field("elapsed_ms")]].concat()
        );
    }

    #[test]
    fn a_pick_is_a_line_in_the_history() {
        // So it can be walked back like any other filter.
        let (mut session, view) = opened(model(), "fields");
        press(&mut session, &view, &[Key::Enter]);
        let history = session.history();
        assert_eq!(
            history.input_into(history.entry_count()),
            "filter field(count)"
        );
    }

    #[test]
    fn by_event_up_and_down_move_from_group_to_group_past_their_fields() {
        let (mut session, view) = opened(grouped_model(), "fields by event");
        assert_eq!(
            session.sidebar_text(),
            "foo one [foo.1]\n  x\nfoo two [foo.2]\n  a\n  y\nload ok\n  path\n  size\n<no message> [.1]\n  z"
        );
        // A group is selected by the whole of its label.
        assert_eq!(selected(&session, &view), "foo one [foo.1]");
        press(&mut session, &view, &[Key::Down]);
        assert_eq!(selected(&session, &view), "foo two [foo.2]");
        press(&mut session, &view, &[Key::Down, Key::Down, Key::Down]);
        assert_eq!(selected(&session, &view), "<no message> [.1]");
        press(&mut session, &view, &[Key::Up]);
        assert_eq!(selected(&session, &view), "load ok");
    }

    #[test]
    fn right_goes_into_a_group_whose_fields_up_and_down_go_round_until_left() {
        let (mut session, view) = opened(grouped_model(), "fields by event");
        press(&mut session, &view, &[Key::Down, Key::Right]);
        // The name, not the indent in front of it.
        assert_eq!(selected(&session, &view), "a");
        // Round, rather than out of the group or into the next.
        press(&mut session, &view, &[Key::Down]);
        assert_eq!(selected(&session, &view), "y");
        press(&mut session, &view, &[Key::Down]);
        assert_eq!(selected(&session, &view), "a");
        press(&mut session, &view, &[Key::Up]);
        assert_eq!(selected(&session, &view), "y");
        // Right again goes no deeper.
        press(&mut session, &view, &[Key::Right]);
        assert_eq!(selected(&session, &view), "y");
        press(&mut session, &view, &[Key::Left]);
        assert_eq!(selected(&session, &view), "foo two [foo.2]");
        // And left again goes no further out.
        press(&mut session, &view, &[Key::Left, Key::Down]);
        assert_eq!(selected(&session, &view), "load ok");
    }

    #[test]
    fn home_end_and_the_page_keys_stay_inside_an_open_group_without_going_round() {
        // Up and down go round a group's fields, but these are for getting
        // to an end, and going round would make the end impossible to find.
        let (mut session, view) = opened(grouped_model(), "fields by event");
        press(&mut session, &view, &[Key::End]);
        assert_eq!(selected(&session, &view), "<no message> [.1]");
        press(&mut session, &view, &[Key::Home, Key::PageDown]);
        assert_eq!(selected(&session, &view), "foo two [foo.2]");
        press(&mut session, &view, &[Key::Right, Key::End]);
        assert_eq!(selected(&session, &view), "y");
        press(&mut session, &view, &[Key::PageDown]);
        assert_eq!(selected(&session, &view), "y");
        press(&mut session, &view, &[Key::Home]);
        assert_eq!(selected(&session, &view), "a");
        press(&mut session, &view, &[Key::PageUp]);
        assert_eq!(selected(&session, &view), "a");
    }

    #[test]
    fn a_field_inside_a_group_is_picked_on_its_own() {
        let (mut session, view) = opened(grouped_model(), "fields by event");
        press(&mut session, &view, &[Key::Down, Key::Right]);
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(filter(&session), "field(a)");
        // The group is marked only once all of it is in.
        assert_eq!(marked(&session), ["  a"]);
        // And the keys stay inside the group after the pick.
        assert_eq!(selected(&session, &view), "a");
    }

    #[test]
    fn picking_a_group_toggles_all_its_fields() {
        let (mut session, view) = opened(grouped_model(), "fields by event");
        press(&mut session, &view, &[Key::Down, Key::Enter]);
        assert_eq!(filter(&session), "field(a) | field(y)");
        assert_eq!(marked(&session), ["foo two [foo.2]", "  a", "  y"]);
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(filter(&session), "");

        // With some of it in, the rest is added rather than the part taken
        // out: it is taken out once the whole of it is in.
        press(&mut session, &view, &[Key::Right, Key::Down, Key::Enter]);
        assert_eq!(filter(&session), "field(y)");
        press(&mut session, &view, &[Key::Left, Key::Enter]);
        assert_eq!(filter(&session), "field(y) | field(a)");
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(filter(&session), "");
    }

    #[test]
    fn a_group_is_picked_whole_whatever_the_filter_lists_of_it() {
        // The pick is for the group, which is all of its fields; the filter
        // only says which are worth showing.
        let (mut session, view) = opened(grouped_model(), "fields by event si");
        assert_eq!(session.sidebar_text(), "load ok\n  size");
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(filter(&session), "field(path) | field(size)");
    }

    #[test]
    fn a_group_typed_into_the_filter_is_marked_as_picked() {
        // `group(foo.2)` is read into its fields, which is what the side bar
        // looks for.
        let (mut session, view) = opened(grouped_model(), "filter group(foo.2)");
        session.handle_input("fields by event", &view);
        assert_eq!(marked(&session), ["foo two [foo.2]", "  a", "  y"]);
    }

    /// The filter `toggle` leaves for `fields`, written back out as a line.
    fn toggled(filter: &str, fields: &[&str]) -> String {
        let filter = (!filter.is_empty()).then(|| {
            let args = crate::cmd::args::parse_args(filter).unwrap();
            Predicate::parse(&args, &Model::new()).unwrap()
        });
        let fields: Vec<String> = fields.iter().map(|f| f.to_string()).collect();
        toggle(filter, &fields).map_or(String::new(), |p| p.to_string())
    }

    #[test]
    fn a_field_is_anded_with_the_rest_of_the_filter_which_is_left_as_it_was() {
        assert_eq!(toggled("level == 3", &["a"]), "(level == 3) & field(a)");
        assert_eq!(
            toggled("level & field(a) & message", &["b"]),
            "(level & (field(a) | field(b))) & message"
        );
        assert_eq!(
            toggled("level & field(a) & message", &["a"]),
            "level & message"
        );
        // A group's fields go in one at a time, ORed as a chain would be.
        assert_eq!(
            toggled("level", &["a", "b"]),
            "level & (field(a) | field(b))"
        );
        assert_eq!(
            toggled("field(a) & level", &["b", "c"]),
            "((field(a) | field(b)) | field(c)) & level"
        );
    }

    #[test]
    fn a_field_outside_the_top_level_conjunction_is_not_in_the_filter() {
        // `level | field(a)` keeps events without `a`, so `a` is added rather
        // than the other taken out.
        assert_eq!(
            toggled("level | field(a)", &["a"]),
            "(level | field(a)) & field(a)"
        );
        // And a disjunction of anything but fields is not one of fields.
        assert_eq!(
            toggled("field(a) | level", &["b"]),
            "(field(a) | level) & field(b)"
        );
    }

    #[test]
    fn a_toggled_filter_reads_back_as_itself() {
        // It is run as a line, so what it writes has to parse to the filter it
        // was written from.
        for filter in ["", "level", "field(a)", "level & (field(a) | field(b))"] {
            for fields in [&["a"][..], &["a", "b", "c"]] {
                let toggled = toggled(filter, fields);
                let args = crate::cmd::args::parse_args(&toggled).unwrap();
                let read = match args.is_empty() {
                    true => String::new(),
                    false => Predicate::parse(&args, &Model::new()).unwrap().to_string(),
                };
                assert_eq!(read, toggled, "{filter}");
            }
        }
    }

    /// A model of spans in a tree: two `request` spans with the same fields
    /// and a third with others, a `handler` inside each and a `db` inside
    /// one of those, and `boot` and `startup` at the top with no fields,
    /// another `db` inside `boot`. `route` is a field of a span and of an
    /// event both; `count` is only ever an event's, and `id`, `method`,
    /// `path` and `sql` only ever a span's.
    fn spans() -> Model {
        Model::from_lines([
            r#"{"level":"INFO","fields":{"message":"m","count":1},"spans":[{"name":"request","method":"GET","path":"/"}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"request","method":"GET","path":"/"},{"name":"handler","route":"/"}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"request","method":"GET","path":"/"},{"name":"handler","route":"/"},{"name":"db","sql":"x"}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"request","method":"PUT","path":"/a"},{"name":"handler","route":"/a"}]}"#,
            r#"{"level":"INFO","fields":{"message":"n","route":"r"},"spans":[{"name":"startup"}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"request","id":7},{"name":"handler","route":"/b"}]}"#,
            r#"{"level":"INFO","fields":{"message":"m"},"spans":[{"name":"boot"},{"name":"db","sql":"y"}]}"#,
        ])
    }

    /// What `fields by span` draws for [`spans`].
    const SPANS: &[&str] = &[
        "boot, startup",
        "└─ db [db.1]",
        "      sql",
        "request [requ.1]",
        "│  method",
        "│  path",
        "└─ handler [hand.1]",
        "   │  route",
        "   └─ db [db.2]",
        "         sql",
        "request [requ.2]",
        "│  id",
        "└─ handler [hand.2]",
        "      route",
    ];

    #[test]
    fn without_by_the_fields_of_events_and_of_spans_are_listed_once_each() {
        // `route` is carried by both, and is still one field to pick.
        assert_eq!(listed(spans(), "").1, "count\nid\nmethod\npath\nroute\nsql");
        assert_eq!(listed(spans(), "t").1, "count\nmethod\npath\nroute");
    }

    #[test]
    fn by_event_lists_none_of_the_fields_only_spans_carry() {
        assert_eq!(listed(spans(), "by event").1, "m\n  count\nn\n  route");
    }

    #[test]
    fn by_span_lists_the_groups_of_spans_fields_under_them_in_a_tree() {
        // The two `request` spans with the same fields are one group, and so
        // are the `handler`s inside them; `boot` and `startup` carry the same
        // fields -- none -- and share a label, as two messages do. The tree
        // carries on down past a group's fields to the groups inside it, so
        // the fields read as the group's and not as the next one's. `count`
        // is only ever an event's, so it is not listed at all.
        assert_eq!(
            listed(spans(), "by span"),
            ("Fields by span".to_owned(), SPANS.join("\n"))
        );
        // Ids as `by event` makes them, numbered across the whole tree: the
        // `db` inside `boot` shares its id with the one inside `handler`.
        assert_eq!(
            bold(spans(), "by span"),
            ["db.1", "requ.1", "hand.1", "db.2", "requ.2", "hand.2"]
        );
    }

    #[test]
    fn by_span_the_names_of_a_group_with_the_same_id_are_shown_as_the_first() {
        // With the line down to the groups inside it carried on past them.
        let model = Model::from_lines([
            r#"{"level":"INFO","fields":{},"spans":[{"name":"fetch_a","url":"/"}]}"#,
            r#"{"level":"INFO","fields":{},"spans":[{"name":"fetch_b","url":"/"},{"name":"parse","n":1}]}"#,
        ]);
        assert_eq!(
            listed(model, "by span").1,
            "fetch_a\n│  url\n└─ parse\n      n"
        );
    }

    #[test]
    fn by_span_a_group_with_no_fields_is_drawn_without_an_id() {
        // Nor numbered among those with one: the `req` inside is the only
        // `req` there is to pick.
        let model = || {
            Model::from_lines([
                r#"{"level":"INFO","fields":{},"spans":[{"name":"req"},{"name":"req","x":1}]}"#,
            ])
        };
        assert_eq!(listed(model(), "by span").1, "req\n└─ req\n      x");
        assert_eq!(bold(model(), "by span"), ["req"]);
    }

    #[test]
    fn a_label_of_several_names_may_be_broken_between_them() {
        // Broken, the label carries on under the tree it hangs from, so the
        // continuation reads as part of it and not as a group of its own.
        let line = |spans: &str| {
            format!(r#"{{"level":"INFO","fields":{{}},"spans":[{{"name":"root"}},{spans}]}}"#)
        };
        let lines = [
            line(r#"{"name":"a_one","y":1}"#),
            line(r#"{"name":"b_two","y":1}"#),
            line(r#"{"name":"c","x":1}"#),
        ];
        let model = Model::from_lines(lines.iter().map(String::as_str));
        let sidebar = run(model, "by span")
            .expect("`fields` ran")
            .view_state
            .side_bar
            .expect("`fields` shows a side bar");
        assert_eq!(
            sidebar.display(),
            "root\n├─ a_one, b_two\n│     y\n└─ c\n      x"
        );
        assert_eq!(
            sidebar.breaks(),
            [Breaks {
                line: 1,
                at: vec![10],
                prefix: "│  ".to_owned(),
            }]
        );
    }

    #[test]
    fn by_span_takes_any_prefix_of_span_or_the_plural_of_either() {
        for args in ["by s", "by span", "by spans", "by spans ro"] {
            assert_eq!(
                listed(spans(), args).0.split(" >> ").next(),
                Some("Fields by span"),
                "{args}"
            );
        }
        assert_eq!(listed(spans(), "by events").0, "Fields by event");
        // Two of them are one too many, as two of `by event` are.
        let Err(error) = run(spans(), "by span by event") else {
            panic!("`by span by event` is one argument too many");
        };
        assert_eq!(
            error.message(),
            "Unexpected argument: atomic argument: `by`"
        );
        let Err(error) = run(spans(), "by spanss") else {
            panic!("`spanss` is no word for `by`");
        };
        assert_eq!(
            error.message(),
            "Expected `event`, `span` or `current` after `by`: found atomic argument: `spanss`"
        );
    }

    #[test]
    fn by_span_a_filter_lists_the_groups_it_finds_and_the_groups_they_are_in() {
        // By a field: `sql` is both `db`s', and the groups they are inside are
        // listed for them to hang from, without the fields the filter does
        // not hold.
        assert_eq!(
            listed(spans(), "by span sq"),
            (
                "Fields by span >> `sq`".to_owned(),
                [
                    "boot, startup",
                    "└─ db [db.1]",
                    "      sql",
                    "request [requ.1]",
                    "└─ handler [hand.1]",
                    "   └─ db [db.2]",
                    "         sql",
                ]
                .join("\n")
            )
        );
        // By a name, with all of its fields. The groups inside it are not
        // listed, so there is no line down to them.
        assert_eq!(
            listed(spans(), "by span hand").1,
            "request [requ.1]\n└─ handler [hand.1]\n      route\nrequest [requ.2]\n└─ handler [hand.2]\n      route"
        );
        // A group with no fields is not found by its name: it is listed only
        // for the groups inside it.
        assert_eq!(
            listed(spans(), "by span star").1,
            "No fields or spans containing `star`."
        );
        assert_eq!(
            listed(spans(), "by span nonesuch").1,
            "No fields or spans containing `nonesuch`."
        );
    }

    #[test]
    fn by_span_an_id_with_a_number_lists_the_group_it_is_the_id_of() {
        assert_eq!(
            listed(spans(), "by span requ.2"),
            (
                "Fields of `requ.2`".to_owned(),
                "request [requ.2]\n   id".to_owned()
            )
        );
        // With the groups it is inside, as a filter of text lists them.
        assert_eq!(
            listed(spans(), "db.2 by span").1,
            "request [requ.1]\n└─ handler [hand.1]\n   └─ db [db.2]\n         sql"
        );
        // Naught is every group with the id.
        assert_eq!(
            listed(spans(), "by span db.0").1,
            listed(spans(), "by span sq").1
        );
        assert_eq!(
            listed(spans(), "by span db.3").1,
            "No group of spans with the id `db.3`."
        );
        // Quoted, it is text to look for, which neither a field nor a name
        // holds.
        assert_eq!(
            listed(spans(), "by span 'request.1'").1,
            "No fields or spans containing `request.1`."
        );
        // And what is not an id has to be quoted, as it does by event.
        let Err(error) = run(spans(), "by span reques.1") else {
            panic!("`reques.1` is no id");
        };
        assert!(error.to_string().contains("Expected the id"), "{error}");
    }

    #[test]
    fn by_span_with_no_spans_says_so() {
        assert_eq!(listed(model(), "by span").1, "No fields.");
    }

    #[test]
    fn by_span_the_keys_move_from_group_to_group_and_into_their_fields() {
        let (mut session, view) = opened(spans(), "fields by span");
        // `boot, startup` has no fields, so the keys start on the group
        // inside it, and up does not reach it.
        assert_eq!(selected(&session, &view), "db [db.1]");
        press(&mut session, &view, &[Key::Up]);
        assert_eq!(selected(&session, &view), "db [db.1]");
        press(&mut session, &view, &[Key::Right]);
        assert_eq!(selected(&session, &view), "sql");
        press(&mut session, &view, &[Key::Down]);
        assert_eq!(selected(&session, &view), "sql");
        press(
            &mut session,
            &view,
            &[Key::Left, Key::Down, Key::Right, Key::Down],
        );
        assert_eq!(selected(&session, &view), "path");
        press(&mut session, &view, &[Key::Left, Key::Down, Key::Down]);
        assert_eq!(selected(&session, &view), "db [db.2]");
        // Down stops at the last group.
        press(&mut session, &view, &[Key::Down, Key::Down, Key::Down]);
        assert_eq!(selected(&session, &view), "handler [hand.2]");
    }

    #[test]
    fn by_span_picking_a_group_toggles_all_its_fields() {
        let (mut session, view) = opened(spans(), "fields by span");
        press(&mut session, &view, &[Key::Down, Key::Enter]);
        assert_eq!(filter(&session), "field(method) | field(path)");
        assert_eq!(
            marked(&session),
            ["request [requ.1]", "│  method", "│  path"]
        );
        // The keys stay on the group, though the list was taken again.
        assert_eq!(selected(&session, &view), "request [requ.1]");
        press(&mut session, &view, &[Key::Down, Key::Right, Key::Enter]);
        assert_eq!(
            filter(&session),
            "(field(method) | field(path)) | field(route)"
        );
        // The other `handler` group carries the same fields, and has none
        // which are not in the filter.
        assert_eq!(
            marked(&session),
            [
                "request [requ.1]",
                "│  method",
                "│  path",
                "└─ handler [hand.1]",
                "   │  route",
                "└─ handler [hand.2]",
                "      route"
            ]
        );
        press(&mut session, &view, &[Key::Left, Key::Up, Key::Enter]);
        assert_eq!(filter(&session), "field(route)");
    }

    #[test]
    fn by_span_a_group_is_known_by_the_groups_it_is_inside() {
        // The two `handler` groups carry the same fields, so the keys on the
        // second have to stay there as the list is taken again, and not go
        // to the first.
        let (mut session, view) = opened(spans(), "fields by span");
        press(&mut session, &view, &[Key::Down; 6]);
        assert_eq!(selected(&session, &view), "handler [hand.2]");
        press(&mut session, &view, &[Key::Enter]);
        assert_eq!(selected(&session, &view), "handler [hand.2]");
    }

    #[test]
    fn span_is_offered_after_by_as_well_as_event() {
        let offered = |line| {
            let args = crate::cmd::args::parse_args(line).unwrap();
            let (last, before) = args.split_last().unwrap();
            complete_arg(
                &model(),
                &InputSource::None,
                before,
                before.len(),
                Some(last),
            )
        };
        assert_eq!(
            offered("by s"),
            Completion::Suggestions(vec!["span ".to_owned()])
        );
        assert_eq!(
            offered("ro by sp"),
            Completion::Suggestions(vec!["span ".to_owned()])
        );
        // A plural is whole already, and finished as the singular would lose
        // a letter.
        assert_ne!(
            offered("by spans"),
            Completion::Suggestions(vec!["span ".to_owned()])
        );
    }

    #[test]
    fn by_current_with_nothing_selected_says_where_to_select_something() {
        // Which is what it shows outside the spans view, the only one with a
        // selection.
        assert_eq!(
            listed(model(), "by current"),
            (
                "Fields of selected".to_owned(),
                "Nothing selected: select a span or an event in the spans view.".to_owned()
            )
        );
    }

    #[test]
    fn by_current_lists_the_group_of_the_selected_event_under_its_message_alone() {
        let (mut session, view) = opened(kinds(), "fields by current");
        assert!(
            session
                .set_sidebar_current(Some(CurrentSelection::Event(EventId::from_index(0))), &view)
        );
        // Not `b`, which shares the fields: a group of events carrying only
        // a message would otherwise list every message of the kind.
        assert_eq!(session.sidebar_text(), "a [a.1]\n  count\n  route");
        // An event whose message is no string shares the group of `a` with
        // other fields, under its own label.
        assert!(
            session
                .set_sidebar_current(Some(CurrentSelection::Event(EventId::from_index(5))), &view)
        );
        assert_eq!(session.sidebar_text(), "<no message> [.1]\n  elapsed_ms");
        // The same selection again changes nothing, so the view need not be
        // told.
        assert!(
            !session
                .set_sidebar_current(Some(CurrentSelection::Event(EventId::from_index(5))), &view)
        );
        assert!(session.set_sidebar_current(None, &view));
        assert!(session.sidebar_text().starts_with("Nothing selected"));
    }

    #[test]
    fn by_current_lists_the_group_of_the_selected_span_alone() {
        // The second span read is the `handler` inside the first `request`:
        // its group is drawn as by span draws it, with its id, but without
        // the group it is inside.
        let (mut session, view) = opened(spans(), "fields by current");
        session.set_sidebar_current(Some(CurrentSelection::Span(SpanId::from_index(1))), &view);
        assert_eq!(session.sidebar_text(), "handler [hand.1]\n   route");
        // `startup` carries no fields.
        session.set_sidebar_current(Some(CurrentSelection::Span(SpanId::from_index(5))), &view);
        assert_eq!(session.sidebar_text(), "No fields.");
        // A filter still applies.
        let (mut session, view) = opened(spans(), "fields by current nonesuch");
        session.set_sidebar_current(Some(CurrentSelection::Span(SpanId::from_index(1))), &view);
        assert_eq!(session.sidebar_text(), "No fields containing `nonesuch`.");
    }

    #[test]
    fn only_by_current_follows_the_selection() {
        let (mut session, view) = opened(spans(), "fields by span");
        assert!(
            !session
                .set_sidebar_current(Some(CurrentSelection::Span(SpanId::from_index(1))), &view)
        );
        assert_eq!(session.sidebar_text(), SPANS.join("\n"));
    }
}
