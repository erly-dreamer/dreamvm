# erly-trace

A quiet patch in a trace can mean the system was idle, or that the trace
port dropped events. A Rust trace viewer can use erly-trace to tell those
cases apart, even after the Erlang node that wrote the capture has stopped.

Start with a file produced by Erlang's `dbg` tracer. The default reader
walks its records in order, turning calls, sends, receives, and gaps into
values you can match on without loading a VM.

## Quick start

Add `erly-trace` to your `Cargo.toml`.

```toml
[dependencies]
erly-trace = "0.1"
```

Read a drop record from the five bytes the trace port writes.

```rust
use erly_trace::events::{TraceEvent, events};

fn main() {
    let record = [1, 0, 0, 0, 3];
    let mut capture = events(&record);
    assert!(matches!(capture.next(), Some(Ok(TraceEvent::Drop(3)))));
    assert!(capture.next().is_none());
}
```

That single record accounts for three missing events. A timeline can mark
the gap explicitly, so a reader knows how much of the trace was observed.

## Choose a reader

- `events` (default) decodes binary trace records. Use `events::events` to
  stop on an error, or `events::event_stream` to look for the next frame.
- `profilers` adds `cprof` call counts, `eprof` text reports, `fprof` trace
  and timing analysis, and `msacc` runtime thread statistics. It also
  includes `ttb` session directories and the `continuous` coordinator.
- `cover` reads coverage exports. The `instrument` feature decodes
  allocator and carrier measurements and is also enabled by `profilers`.

The codecs are pure Rust and forbid unsafe code. The event iterator borrows
your input, while readers for files and session directories can do
synchronous I/O. Use erly-inspect to collect a profile from a live node.

Licensed under `Apache-2.0`.
