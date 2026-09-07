# Sawmill

A terminal tool for displaying, processing, and querying logs and traces. Input is
newline-delimited JSON from `tracing_subscriber::fmt().json()`, read either from files
or from a command's output as it runs.

## Commands

```
cargo test                       # 211 tests
cargo clippy --all-targets
cargo +nightly fmt
cargo run -- -f a.log b.log      # read files
cargo run -- cargo build         # run a command, read its logs
cargo run -- -s session.json -f a.log
```

The TUI needs a real terminal; run under a pipe it exits with `error: terminal: ...`.
To drive it non-interactively, spawn it under a pty (Python's `pty.fork`).

## Architecture

Data flows one way:

```
input (files, or a command's stdout+stderr)
  -> json::Event    deserialized 1:1 from tracing's output, one per line
  -> model::Model   interned, cross-linked, ordered by time
  -> tui            the screen
```

| module | what it holds |
| --- | --- |
| `main.rs` | clap `Args`, converted into `Options`. Nothing else. |
| `lib.rs` | `Options` and its `validate`, then `run_tui`. |
| `json.rs` | `Event`, `Span`, `Level`: the wire format. Every field is `Option` because the JSON formatter gates each one behind a builder flag. |
| `model.rs` | `Model`: events, spans, source files and directories, threads. |
| `input/` | The `Input` trait; `FileInput` (reread from disk) and `CommandInput` (`sh -c`, a reader thread per pipe). |
| `tui/` | `Tui` state and event loop, in `mod.rs`; `Screen` layout and the panel block in `screen.rs`; line wrapping in `wrap.rs`. ratatui with the crossterm backend, reached through `ratatui::crossterm`. |
| `session/`, `run.rs` | Empty stubs. |

Worth knowing before touching `model.rs`:

- tracing's JSON carries no span ids, only a name and fields repeated on every event
  in the span. Identity is inferred from the whole root-to-leaf path:
  `SpanKey = (parent, name, field_digest)`.
- `EventId`, `SpanId`, `FileId` and `DirectoryId` are one-based `NonZeroUsize`
  newtypes, so `Option<Id>` is the same size as `Id`. `from_index`/`index` convert.
- Lists are kept sorted as things are inserted (`event_position`, `span_position`,
  `binary_search_by`), never sorted afterwards -- events can arrive out of order and
  a span's `first_time` can move earlier after it has been placed.

## Current state

Only the command line and the TUI skeleton are reachable from `main`. `json`, `model`
and `input` are finished and tested, but nothing calls them yet, so `cargo build`
prints about 37 dead-code and unused-import warnings. **This is expected -- do not
"fix" them by deleting code.** They clear as the modules are connected.

The TUI draws four empty panels and echoes typed text; Ctrl-C quits. Nothing sits
behind it yet.

## Conventions

**Docs.** `///` on every public item, and on private ones whose reason is not obvious.
Say *why*: most doc comments here exist to record a quirk of tracing's output or an
invariant that makes the code look wrong until you know it. Use `--`, never an em
dash.

**Comments.** For the non-obvious decision, not for the code. If a line reads as a
mistake until you know something, that something goes in a comment.

**Tests.** `#[cfg(test)] mod tests` at the bottom of the file it tests; there is no
`tests/` directory. Names are full sentences -- `an_empty_span_list_is_kept_as_one`,
`the_side_panel_takes_a_quarter_of_the_width_on_the_right`. Tests use private fields
freely. Shared helpers (`event`, `model`, `typed`, `drawn`) go at the top of the test
module. Cover the edge case, and say in a comment why that case matters. New code
arrives with its tests.

**Errors.** `Result<_, Vec<String>>`: collect every problem and report them all, never
just the first. Messages are lowercase with no trailing period, prefixed by their
source -- `src/main.rs:20: expected value`, `` `cargo build` (stderr): ... ``.

**Rust.** Edition 2024; let-chains and `#[allow(..., reason = "...")]` are in use.
`#[derive(Debug, Clone, PartialEq)]` on data types by default.

## Version control

Do not commit. Leave version control to the user.

## Instructions

Do not generate documentation unless explicitly asked.
