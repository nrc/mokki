# Mökki - a tool for analyzing tracing and log data

CAUTION: this is very early, experimental software and you shouldn't trust it. It is mostly written using an LLM, though with a human very much in the loop. All prose is human-written. The code is lightly-reviewed and (I think) well-tested, but it isn't nice to read. Mökki can run commands as sub-processes, this is very OS-specific and I've only tested on MacOS. In particular killing child processes on Windows may not work in all circumstances.

Currently just a TUI, but designed to support multiple frontends. Can run a program and process its stdout, or process log files. Processes the output of [tracing](https://docs.rs/tracing/latest/tracing/) in [JSON format](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/fmt/format/struct.Json.html).

## User guide

- Install using `cargo install mokki --version 0.0.1-prerelease`, then run using `mokki`, or build and run from source by cloning this repo and using `cargo run`.
- Mökki analyzes tracing output in JSON format. Using the tracing-subscriber crate, you'll need to add the `json` feature (in your Cargo.toml). When configuring the tracing subscriber, you'll need something like `tracing_subscriber::fmt().json()` (the call to `json` sets the output to JSON). The subscriber can be configured pretty much any way as long as it's emitting JSON.
- You can use Mökki to analyze logging live or from a file
  - Live, use something like `mokki -- RUST_LOG=DEBUG target/debug/examples/tcp_echo --some-flag` (you might not need to set `RUST_LOG` depending how your tracing is configured, or you might want to specify a working directory using `-C`).
  - From a file, use something like `mokki -f out.json` (Mökki will watch the file and changes should be quickly available).
- In either case, Mökki will create a session file to store session state, by default called `mokki-session.json`. This does not store the tracing data itself, but will apply session history to the current data.
- After first use, you can run Mökki in the same location to carry on where you left off with the same data and session.
  - See note below.
- In Mökki, you enter commands in the command panel (at the bottom) and data is displayed in the main panel (large panel in the middle). A short status is displayed at the top, and some commands will open a side panel (close it by hitting `esc`). Navigate between panels using `ctrl` + `tab` or using `f1`, `f2`, or  `f3`. Type `h` to get help and `q` to quit.
- Some useful examples:
  - Filter by level, show only warnings and errors: `f &= level >= warn`.
  - Filter by module, show only events from ts_runtime: `f &= target >>> 'ts_runtime::'`
  - To show all an event's fields, select the event in the main panel and press `f` to show its fields in the side panel. In the side panel, select the field or group of fields to show and press `+`, the column(s) should appear in the main panel.
  - To sort by a field and hide any events without that field: `sort field(foo)!` (this might work better in events view, use `v e` to switch).
  - To group by message and a field: `g message field(foo)`.
  - To find outliers in a column (keeping the current filter): `f &= out(field(foo))`.
- tracing's JSON output has no span ids, so Mökki tells spans apart by name, fields, and parent. Recording a field after a span has started (`Span::record`) therefore shows as a second span from that point on.

Note: if using the default session file and that file would cause a command to be executed, Mökki will ask for confirmation before running it. If you specify the session file, this will not be checked. CAUTION: never use `-s` to use a session file you do not trust!

## Usage

(substitute `cargo run --` for `mokki` if running using Cargo)

```
mokki [OPTIONS] [text]...

Arguments:
  [text]...  Input filenames if -f is given, otherwise a command line string

Options:
  -f                Treat the trailing text as a list of input filenames, not a command line
  -s <filename>     Session file to use
  -C, --dir <dir>   Directory to run the command line in
      --no-persist  Do not persist the session to a session file
      --no-watch    Do not watch files for changes
  -h, --help        Print help
  -V, --version     Print version
```

## Features

- Sort, filter, group, and search data.
- Summarize events and spans using histograms (`view ... hg`) or by coalescing (`squash`).
- Outlier identification (`f out(...)`).
- Group events by span in a tree of spans (`view spans`).
- Show only relevant columns of data (`col`).
- Correlate columns of data using equivalences (`col eq` and `col pr`).
- Persisted sessions with rich history support.

TODO:

- If attached to a loggee process, restart with managed parameters to control log output.
- Support multiple logged processes.
- Correlate logs from multiple files/processes.
