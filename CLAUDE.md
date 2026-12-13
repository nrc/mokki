# Mokki

A terminal tool for displaying, processing, and querying logs and traces. Input is
newline-delimited JSON from `tracing_subscriber::fmt().json()`, read either from files
or from a command's output as it runs.

## Commands

```
cargo test                       # about 1200 tests
cargo clippy --all-targets
cargo +nightly fmt
cargo run -- -f a.log b.log      # read files
cargo run -- cargo build         # run a command, read its logs
cargo run -- -s session.json -f a.log
cargo run -- -f test-data/mock.log   # a thousand events to play with
```

The TUI needs a real terminal; run under a pipe it exits with `error: terminal: ...`.
To drive it non-interactively, spawn it under a pty (Python's `pty.fork`), write the
keys into it and read the screen back -- typing faster than it redraws interleaves the
characters, so leave a beat between lines. An escape sequence (F1, the arrows) has to
go in a single write: written a character at a time, the ESC is read as a key of its own
and the rest typed as letters.

## Architecture

Data flows one way:

```
input (files, or a command's stdout+stderr)
  -> json::Event    deserialized 1:1 from tracing's output, one per line
  -> model::Model   interned, cross-linked, ordered by time
  -> session        State (what to show) + View state (what is on the screen)
  -> tui            the screen
```

A typed line goes the other way: the TUI hands it to the `Session`, which parses it,
finds its `Command`, and runs it. A command is handed the `Session` and changes it in
place; a failing one has its `State` and `ViewState` put back by `handle_input`, so
anything else it touches -- the history, the input -- it must leave alone until the
line is sure to run.

| module | what it holds |
| --- | --- |
| `main.rs` | clap `Args`, converted into `Options`. Nothing else. |
| `lib.rs` | `Options` and its `validate`, `parse_input`, then `run_tui`. |
| `errors.rs` | `Error`, `UserError` and `InputError`: a failure which ends the program, a line the user has to be told about, and where in that line it was. |
| `data/json.rs` | `Event`, `Span`, `Level`: the wire format. Every field is `Option` because the JSON formatter gates each one behind a builder flag. |
| `data/model.rs` | `Model`: events, spans, source files and directories, threads. A thread is its id and its name together, since an id is only unique in one process. |
| `data/number.rs` | `Number`: a number from the log or a typed line, kept whole where it is whole, since an `f64` cannot tell ids past 2^53 apart. |
| `data/equivalence.rs` | Which fields are read as one; see `Equivalences`. |
| `data/filter.rs` | Reading a filter and a search term against an event, and ordering two events by a column. A `Predicate` is compiled into a `Filter` once per render, its literals read as what they are compared with, rather than for every event. |
| `data/detail.rs` | `Detail`: the path, columns, tree and fields `detail` lists for a span or event. |
| `data/display.rs` | `Renderer`: a `Model` and a `State` into the `Table` the main panel draws, holding what every table of one rendering shares. `Cache` keeps renderings by `State`, and drops them all once the model's hash has changed. |
| `input/` | The `Input` trait; `FileInput` (reads only what was appended to each file, and every file again from the start when one was written again or cut short, which `Input::rewritten` reports) and `CommandInput` (`sh -c`, a watchdog `sh` which kills the command's process group however this process ends, a reader thread per pipe, and the `Output` of lines which are not events); `Watcher`, a watch on the directories of the input files. |
| `cmd/` | `Command` and `lookup_cmd`, which finds one, in `mod.rs`; a line into a `ParsedCmd` in `parse.rs`; its arguments in `args.rs`; `filter`'s grammar in `predicate.rs`. |
| `cmd/cmds/` | One file per command, each an `impl Command` block and the function it runs. `COMMANDS` in `cmds/mod.rs` is the list, and the order the help prints them in; the helpers commands share are there too. `column_tree.rs` is behind `navigate`'s lists -- spans, files and targets as trees, threads flat (an `Axis` with no separator): each is an `Axis`, and picking a value toggles it in the filter, as the literal the `Axis` makes of it -- an unnamed thread's id is a number. |
| `session/` | `Session`, `State` and the `SidebarController` trait in `mod.rs`; `ViewState`, the `View` trait and the status bar in `view.rs`; the frames a command can be walked back through in `history.rs`; the session file in `persist.rs`; the thread rereading watched input in `reload.rs`; a side bar of paths drawn as a tree in `tree.rs`, with the `branch` and `rail` every tree on the screen is drawn with. |
| `tui/` | `Tui` state, the event loop and the frame's layout, in `mod.rs`; keys and the `Focus` in `events.rs`; drawing the main panel, the side panel and the status bar in `main_panel.rs`, `side_panel.rs` and `status_bar.rs`; the helpers their tests share in `test_utils.rs`; the command input in `prompt.rs`; `Screen` layout and the panel block in `screen.rs`; the spans view's tree and walking it in `span_tree.rs`; line fitting in `wrap.rs`. ratatui with the crossterm backend, reached through `ratatui::crossterm`. One of the main panel, the side panel and the prompt has the `Focus`: F1, F3 and F2 go straight to each, ctrl-tab and ctrl-shift-tab step round the panels on the screen, and esc goes back to the prompt. In the spans view, right and left open and close the selected span, with shift the spans inside it too, and tab and shift-tab do the same for every span on show with its name. In every view, `f` runs `fields by current`, `d` runs `detail` and `s` un-squashes the selected row. |

Worth knowing before touching `model.rs`:

- tracing's JSON carries no span ids, only a name and fields repeated on every event
  in the span. Identity is inferred from the whole root-to-leaf path: the parent, the
  name and the fields, as `write_span_key` writes them. So a field recorded after a span
  has started (`Span::record`) makes the events after it those of another span, which
  nothing in the output can tell from a second span of that name.
- `EventId`, `SpanId`, `FileId` and `DirectoryId` are one-based `NonZeroUsize`
  newtypes, so `Option<Id>` is the same size as `Id`. `from_index`/`index` convert.
  They are positions, so mean nothing in another model. Replacing the model goes through
  `Session::replace_model`, which drops the ones the session keeps
  (`Squash::unsquashed`); anything else which keeps an id has to be dropped there, or
  checked against the model as `fields by current` does. The view keeps ids too -- its
  selections, in `Tui::selected` and `SpanNav` -- and drops them in `Tui::forget_ids`,
  once `Session::take_model_replaced` says to. A span's `path` is made of names and
  numbers (`request.2`) rather than of these ids, so is safe to keep.
- A whole number is an `i128` (`Value::Int`, `Number::Int`) so that both a `u64` and an
  `i64` fit, but only from `i64::MIN` to `u64::MAX`: past that `serde_json` reads a float.
- Lists are kept sorted as things are inserted (`event_position`, `span_position`,
  `binary_search_by`), never sorted afterwards -- events can arrive out of order and
  a span's `first_time` can move earlier after it has been placed.
- The model's hash, which the render cache is checked against, is folded together as things
  arrive (`Model::mix`): each event, each new span's key and each new file's name.
  Anything new the model holds which an event names only by id has to be mixed in
  as it is interned, or two different models can hash the same.
- The watch on the files named at start-up begins before they are read (`Watched`), so
  a write between the two is not missed.
- A watched file which only grew is read from where the last read stopped, and its
  events are added to the model (`Reloaded::Added`). Only a file written again or cut
  short -- told apart by the last bytes read no longer being where they were --
  rebuilds the model from scratch.
- A parsed `json::Event` takes about ten times the memory of its line, so a whole log
  of them is never held at once: `FileInput::read_into` puts each straight into the
  model. Only a file written again still goes through the queue.

Worth knowing before touching commands:

- A typed word finds its command by prefix, on the name or on any alias, so `se` is
  `search` and `q` is `exit` via `quit`. A word which is a whole name or alias is not
  ambiguous however many longer names start with it: `h` runs `help` though `history`
  and `highlight` begin with it. Completion asks the other question -- what the user
  might be typing -- so it offers all three.
- `Command::historic` says whether running it puts a frame in the history. The
  commands which leave the session showing what it was showing are left out -- `help`
  and the side bars (`history`, `show`, `fields`, `detail`, `navigate`, `stdout`), `exit`, `clear`, and the ones which change the input (`open`, `close`,
  `run`, `refresh`) -- and a walk through the frames stays where it is when one of
  them runs.
- A `-` is part of a word only between two word characters (`with-context`); anywhere
  else a leading `-` is a sign, so `a>-1` is `a`, `>`, `-1`.
- A field's name is written with its quotes wherever a line is written out
  (`field('a b')`, by `Column`'s `Display`), so that it can be read back in; a heading
  has the bare name.
- Text compared with `level`, `date` or `time` has to read as one, or the filter is
  refused as it is typed (`check_literal`): it would otherwise be false of every event.
- A column required by `sort COL!` (`State::sort_filters`) is a filter too, so anything
  which reads `State::filter` should consider both.
- `id_label` (`cmds/mod.rs`) draws an id beside a name for both `fields` and
  `navigate`; `session::tree::is_inside` is the one check for a path being inside
  another, a level at a time.

Worth knowing before touching the search:

- `search TERM with-context N` (`State::search_context`) also shows the N rows either
  side of each event the search keeps. They are counted in rows of each table after
  it is sorted (`sorted_table`, `in_context`), so in the spans view only within a
  span's own table, and in the grouped view only within a group. Context comes from
  events which pass the filter (`filter::filtered`) and never adds a group of its own
  or changes a group's ranges; histograms ignore it.
- Switching between the events and spans views drops the context; grouping and
  ungrouping within the events view do not. Change the view with `State::set_view`,
  which sees to it.

Worth knowing before touching `squash`:

- Events are squashed in `sorted_table`, after the sort and the search context, so the
  context is counted in rows before they are squashed. That covers the events view,
  each group and each span's table; histograms are never squashed.
- A squashed row's count, `[n] `, starts its first cell, except in the spans view, where
  the tree column beside an event is empty and the count is drawn there, right-aligned, from
  `Table::counts`. A span's `(n)` counts events, not rows (`Table::events`).
- Spans are squashed in `span_nodes`. A squashed `SpanNode` holds every member in
  `spans`, and its children -- those of every member -- are sorted and squashed again.
  To the view it is its first member: its `id` and `path` are the first span's.
- A cell the rows differ in is a range for numbers and times -- `a..=b`, or a span's
  time notation for `time` -- and otherwise the shared start of the texts and `...`.
  Search marks are kept only in cells every row shares.

- `s` un-squashes the selected row by adding it to `Squash::unsquashed`, by the first
  event of its run. Every view reads that one list, so a row un-squashed in one is
  un-squashed in another where a run there starts with the same event.

Worth knowing before touching the main panel:

- The selection is kept by what is selected rather than by row, so that it holds as rows
  arrive, or are sorted or grouped: by event in `Tui::selected` for the events and grouped
  views, and in `SpanNav` for the spans view. A histogram's row is no event, so is kept by
  its position, and is nothing to `fields by current`.
- There is no vertical scroll to keep: each frame is scrolled to put the selected row in
  the middle (`centred`).
- No column is shrunk below `SHRINK_LIMIT`, or what it asks for if that is less. A table
  still too wide is drawn whole off the screen and a window of it copied
  (`draw_columns`), since ratatui scrolls a table only by rows. Left and right move the
  window, or alt with them in the spans view, whose tree column stays put.
- What only drawing knows -- the panel's height, where a step sideways goes -- is left in
  a `Cell` for the next key (`body_height`, `x_steps`).

Worth knowing before touching the history:

- A frame holds the state as it was *before* its own line ran, so the line which left
  the session in a frame's state is the line of the frame before it
  (`History::input_into`). The side bar and the indicator above the prompt both show
  it that way round, so a line and the summary under it are two halves of one thing.
- Entries are numbered back from the newest: 0 is the state the session is in now, 1
  is the frame the last command ran from. The side bar keeps no selection of its own;
  it reads `History::current_index` on every refresh, so the arrows in the panel and
  shift-and-an-arrow at the prompt are one walk.
- The history keeps the canonical line -- the command's own name, the spacing
  squeezed (`Command::canonical`) -- while the prompt keeps what the user typed. They
  are two different lists.

Worth knowing before touching the side panel:

- A `SidebarController` says what it is: whether it takes the focus as it opens,
  whether its lines are wrapped or cut short, and what it has selected. The view
  fits the text to the panel, since only the view knows how wide the panel is.
  `SidebarController::cut` gives the lines cut short in a side bar which otherwise
  wraps.
- A side bar selects a span or event in the main panel with `View::select_in_main`,
  which the TUI acts on once the key has been handled (`Tui::select_item`), since the
  session is locked until then.
- `Session::refresh_sidebar` is called after every line, every step through the history
  and every wake of the TUI (`Tui::catch_up`, for a reload or a command's events), and
  hands the controller the frames, the state at the *newest* end of them and the state
  on the screen. They differ during a walk: the history side bar reads the newest --
  the entry the walk started from must not follow the screen -- and `navigate` reads
  what is shown, since a pick runs from there.

## Current state

The line is read, parsed, dispatched and drawn: `filter`, `search`, `highlight`, `sort`,
`columns`, `group`, `squash`, `fields`, `detail`, `history`, `navigate`, `clear`, `show`, `reset`, `view`, `open`,
`close`, `refresh`, `run`, `stdout`, `help` and `exit` all do something. `group` puts the
table in `ViewMode::Grouped`: a table per group of events sharing a value, or a range of
values, for each column grouped by. `squash` (`State::squash`) folds adjacent rows which are
alike into one row starting `[n] `.

Some of `Model` is built but not yet read outside its tests -- the directory tree,
`by_thread`, and the event lists of files. These are for parts not yet reached.

A command's events after the first look are not read by a thread: its reader threads
wake the view as each arrives, and the TUI calls `Session::read_command` as it wakes.
A command runs in the directory given by `-C`/`--dir`, or `run dir: DIR ...`, kept in
`InputSource::CommandLine` so `refresh` reruns it there. **Do not delete them as unused.**

## Conventions

**Docs.** `///` on every public item, and on private ones whose reason is not obvious.
Say *why*: most doc comments here exist to record a quirk of tracing's output or an
invariant that makes the code look wrong until you know it. Use `--`, never an em
dash.

**Comments.** For the non-obvious decision, not for the code. If a line reads as a
mistake until you know something, that something goes in a comment.

**Tests.** `#[cfg(test)] mod tests` at the bottom of the file it tests; there is no
`tests/` directory. Names are full sentences -- `an_empty_span_list_is_kept_as_one`,
`the_side_panel_takes_its_share_of_the_width_on_the_right`. Tests use private fields
freely. Shared helpers (`event`, `model`, `typed`, `drawn`) go at the top of the test
module. Cover the edge case, and say in a comment why that case matters. New code
arrives with its tests. For anything about the wire format, use a line
`tracing-subscriber` really printed rather than one written from memory: its output has
quirks, such as a span's field called `name` repeating the key.

**Errors.** Starting up: `Result<_, Vec<String>>`, collecting every problem and
reporting them all, never just the first. Messages are lowercase with no trailing
period, prefixed by their source -- `src/main.rs:20: expected value`,
`` `cargo build` (stderr): ... ``.

A mistake in a typed line is a `UserError` instead, which the session catches and
carries on from. An `InputError` carries the span of the word it is about, so the TUI
can draw carets under it, and the suggestions of what could have been typed there.
Those messages are sentences: they are shown to someone in the middle of a line.

**Rust.** Edition 2024; let-chains and `#[allow(..., reason = "...")]` are in use.
`#[derive(Debug, Clone, PartialEq)]` on data types by default.

## Version control

Do not commit. Leave version control to the user.

## Instructions

Do not generate documentation unless explicitly asked -- except within the `tui`
module, where writing docs is fine rather than leaving a `TODO(nrc)`.
