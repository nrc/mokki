# Mökki - a tool for analyzing and comprehending logs

Currently just a TUI, but designed to support multiple frontends. Can run a program and process its stdout, or process log files. Processes the output of [tracing](https://docs.rs/tracing/latest/tracing/) in [JSON format](https://docs.rs/tracing-subscriber/latest/tracing_subscriber/fmt/format/struct.Json.html).

Usage (substitute `cargo run --` for `mokki` if running using Cargo):

```
mokki [OPTIONS] [text]...

Arguments:
  [text]...  Input filenames if -f is given, otherwise a command line string

Options:
  -f                Interpret the trailing text as a list of input filenames rather than a command line
  -s <filename>     Session file to use
      --no-persist  Do not persist the session to a session file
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
