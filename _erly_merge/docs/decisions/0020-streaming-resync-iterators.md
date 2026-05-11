# 0020: Streaming resync iterators for binary-framed trace crates

Status: Accepted
Date: 2026-05-11

## Context

Two pain points surfaced from `rizer-tools` and from the design of
streaming aggregation engines built on `rizer-fprof` and
`rizer-trace-events`.

**Memory ceiling.** `rizer-fprof::parse()` returns
`Vec<FprofEvent>` -- all events in memory before the caller sees
the first one. Production fprof recordings reach multi-GB. The
aggregation engine that consumes them is already streaming-internal
(bounded per-process stack state, never revisiting past events);
the `Vec` is the only thing preventing a true streaming pipeline.
`rizer-trace-events` exposes a `Frames` iterator at the framing
layer, but the event-layer `events()` convenience function also
collects into an implicit iterator that halts on the first error.
Neither crate exposes a streaming path that a memory-bounded engine
can consume directly.

**Truncation causes total loss.** Production trace files are
regularly truncated: `Ctrl-C`, full disk, killed process. The
current `Frames` iterator (in `rizer-trace-events/src/frame.rs`)
sets `self.pos = self.bytes.len()` on the first framing error and
returns `None` on all subsequent calls. Frames 1001 through N are
silently discarded after frame 1000 is corrupt. An aggregation
engine that can handle timing gaps (by resetting per-process state
and emitting a finding) cannot do so because the iterator never
surfaces frames after a bad one.

Both FPROF-001/008 (fprof scope doc) and TRACE-EVT-006
(trace-events scope doc) name the same underlying ask. A two-level
resilience approach was designed: event-level errors-as-values, and
byte-level resync after framing loss.

**Framing format reference.** The binary format is defined by
`dbg.erl`'s `read_term/2` (lines 2667-2693). Each frame is a
5-byte header `[Op, S0, S1, S2, S3]` where
`size = u32::from_be_bytes([S0, S1, S2, S3])`. Op `0x00` means
`size` bytes of ETF follow; Op `0x01` means no body and `size` is
a drop count. Those are the only two valid op bytes.

**What is already decided before this ADR.**

- Both crates remain sans-io (ADR 0002). All resync logic operates
  on the in-memory byte slice. The caller owns I/O.
- The convenience eager API (`Vec`-collecting `events()` /
  `parse()`) stays; the iterator is additive.
- The iterator does not halt on the first error; the caller decides
  whether to skip or stop.

## Decision

### Yielded type: `StreamItem<E>`

The iterator yields `StreamItem<E>` -- a three-variant enum that is
generic over the event type `E`. This replaces the two-variant
`Result<E, Error>` shape that would conflate "this frame decoded
but the payload was malformed" with "the framing itself was lost."

```rust
pub enum StreamItem<E> {
    /// A successfully decoded event.
    Event(E),

    /// A frame was read and its bytes were valid according to the framing
    /// layer, but the payload did not decode into a typed event.
    /// The iterator position advances past the bad frame and continues.
    Error(FramingError),

    /// Framing was lost. The scanner advanced `bytes_skipped` bytes
    /// forward to the next candidate frame header. The iterator then
    /// continues from that position. The caller should treat the gap as a
    /// timing discontinuity (missing events, unknown duration).
    Corruption {
        bytes_skipped: usize,
        /// The framing error that triggered the scan.
        cause: FramingError,
    },
}
```

`FramingError` is a typed error covering the framing and
payload-decode layers: truncated header, truncated body, unknown op
byte, ETF decode failure, and event-shape failure. It carries
enough context for diagnostics but is not a catch-all `String`.

The three-variant shape is preferred over `Result<FrameOrCorruption,
Error>` because the caller's match is flat and each arm has a
distinct meaning: `Event` is the happy path, `Error` is a bad
payload at a known position, `Corruption` is a position we scanned
past and cannot account for. Collapsing `Error` and `Corruption`
into a `Result::Err` or into a nested enum would require a second
match level to distinguish two behaviors the caller almost always
treats differently (skip vs. gap-reset).

The iterator type is named `EventStream<'a>` in both crates:

- `rizer-trace-events`: yields `StreamItem<TraceEvent>`.
- `rizer-fprof`: yields `StreamItem<FprofEvent>`.

### Byte-level resync scanner

When the framing layer encounters any of:

- `TruncatedFrameHeader` (fewer than 5 bytes remain),
- `TruncatedFrameBody` (declared body size exceeds remaining bytes),
- `UnknownFrameOp` (op byte is not `0x00` or `0x01`),

the iterator does not halt. It calls the resync scanner, which
scans forward from the current position one byte at a time looking
for the next candidate frame header.

A candidate is accepted when:

1. The byte at position `p` is `0x00` or `0x01`.
2. The four bytes at `p+1..p+5` decode as a big-endian `u32`
   whose value is within a plausibility bound (at most 16 MiB;
   see below).
3. The declared body fits within the remaining bytes: for Op `0x00`,
   `p + 5 + size <= input.len()`; for Op `0x01`, always satisfied
   (no body).
4. For Op `0x00`: the byte at `p + 5` is `0x83` (the ETF version
   prefix). This is a cheap one-byte probe that eliminates the
   majority of false-positive frame starts mid-payload without
   attempting a full ETF decode.

When a candidate passes all four checks, the iterator emits a
`StreamItem::Corruption { bytes_skipped, cause }` where
`bytes_skipped` is `p - scan_start`. The iterator position moves
to `p` and resumes normal framing from there.

If no candidate is found before the end of input, the iterator
returns `None`. The scan does not wrap or restart.

**Plausibility bound rationale.** The 16 MiB limit
(`MAX_FRAME_SIZE`) rejects payloads that cannot plausibly be a
single ETF term in a trace recording. fprof call records and
trace-event tuples are small (a few hundred bytes at most for GC
info or argument lists). A declared size of 20 MiB almost
certainly means the scanner landed mid-payload on four bytes that
happen to look like a large size field. The bound is not a security
cap (trust model: user-supplied files from their own toolchain);
it is a heuristic to reduce false-positive frame starts. If a
genuine frame exceeds 16 MiB in a future OTP release, the bound
can be raised without changing the API.

**False-positive frame starts.** The resync heuristic cannot
guarantee it lands on a real frame boundary. If it commits to a
false positive, the next `next()` call will likely encounter a
parse failure (ETF decode error, wrong tuple shape), which will
yield another `StreamItem::Error` or trigger another resync scan.
The cost is at most a few extra error items before the scanner
finds the next true frame. The caller already has to handle
`Error` and `Corruption` items; a false-positive resync adds to
that count but does not misidentify an error as a success.

### Iterator API additions

**`rizer-trace-events`** gains:

```rust
pub fn event_stream(bytes: &[u8]) -> EventStream<'_>;

pub struct EventStream<'a> { /* internal */ }

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<TraceEvent>;
}
```

The existing `events()` and `frames()` functions are unchanged.
`events()` is redefined to call `event_stream()` and collect,
preserving the convenience API.

**`rizer-fprof`** gains:

```rust
pub fn iter_events(bytes: &[u8]) -> EventStream<'_>;

pub struct EventStream<'a> { /* internal */ }

impl<'a> Iterator for EventStream<'a> {
    type Item = StreamItem<FprofEvent>;
}
```

`FprofProfile::open()` continues to call `parse()` (which calls
`iter_events()` and collects into `Vec<FprofEvent>`, skipping
`Corruption` and `Error` items for the convenience case -- or
surfacing them as errors; the exact collection policy for the eager
path is a scope-doc concern for `rizer-fprof`). `into_events()`
is unchanged.

The `StreamItem` type is defined once in `rizer-trace-events` and
re-exported by `rizer-fprof`, since `rizer-fprof` already depends
on `rizer-trace-events` for its framing layer. `rizer-fprof`'s
`EventStream` wraps `rizer-trace-events::EventStream` and maps
`TraceEvent -> FprofEvent` at the item level.

### Scope: binary-framed crates only

This ADR applies to `rizer-trace-events` and `rizer-fprof`. Text
formats (`rizer-eprof`, `rizer-crashdump`) have different recovery
shapes: line-oriented or section-marker-based. Resync for text
formats is a separate, per-format concern and is not addressed
here.

## Consequences

**Gains.**

- Memory-bounded streaming engines can process multi-GB trace
  files without loading a `Vec`. The aggregation loop holds at
  most the current working set of per-process stack state.
- Truncated files yield all recoverable events instead of losing
  everything after the first bad frame. The engine can emit a
  finding ("gap at approximately frame 1000, state reset for
  affected processes") and continue.
- The three-variant `StreamItem` makes the caller's contract
  explicit: match on `Event`, decide what to do with `Error`,
  decide what to do with `Corruption`. There is no implicit "the
  iterator stopped; I wonder why."

**Costs.**

- `EventStream` is a new public type in both crates; the scope
  docs gain an API surface entry.
- Callers that previously matched on `Result<Event, Error>` see a
  new type. The convenience `events()` and `parse()` APIs are
  unchanged, so existing callers that do not need streaming are
  unaffected.
- The resync scanner is a new internal code path with its own
  failure modes (false positives, missed boundaries). It requires
  its own fixture coverage with truncated and corrupt files.

**Forecloses.**

- Adding a `tokio` / `async-std` runtime to `EventStream`. The
  iterator is a synchronous Rust iterator over a `&[u8]`. Async
  composition is the caller's responsibility (ADR 0002). A caller
  that wants async streaming wraps the iterator in its own async
  task and yields items as futures.
- Halting-on-first-error as the only iterator mode for the
  streaming path. The existing `events()` convenience function
  already halts implicitly (via collect-and-propagate); any future
  caller that wants halting behaviour uses `take_while` on the new
  `EventStream`.

## Notes

### Resync scanner pseudocode

```rust
fn resync(bytes: &[u8], scan_start: usize, cause: FramingError)
    -> Option<(usize, StreamItem<_>)>
{
    const MAX_FRAME_SIZE: u32 = 16 * 1024 * 1024;

    let mut p = scan_start;
    while p + 5 <= bytes.len() {
        let op = bytes[p];
        if op != 0x00 && op != 0x01 {
            p += 1;
            continue;
        }
        let size = u32::from_be_bytes(bytes[p+1..p+5].try_into().unwrap());
        if size > MAX_FRAME_SIZE {
            p += 1;
            continue;
        }
        if op == 0x00 {
            let body_start = p + 5;
            let body_end = body_start + size as usize;
            if body_end > bytes.len() {
                p += 1;
                continue;
            }
            // Cheap ETF version prefix probe.
            if bytes[body_start] != 0x83 {
                p += 1;
                continue;
            }
        }
        // Candidate found.
        let bytes_skipped = p - scan_start;
        return Some((p, StreamItem::Corruption { bytes_skipped, cause }));
    }
    None
}
```

The main iterator calls `resync` on any framing error and either
yields the `Corruption` item and repositions, or returns `None` if
no candidate was found.

### Example consumer

```rust
let bytes = std::fs::read("big.trc").unwrap();
let mut gap_count = 0usize;
for item in rizer_trace_events::event_stream(&bytes) {
    match item {
        StreamItem::Event(ev) => process(ev),
        StreamItem::Error(e) => {
            eprintln!("bad frame payload: {e}");
            // Skip and continue; iterator does not halt.
        }
        StreamItem::Corruption { bytes_skipped, cause } => {
            gap_count += 1;
            eprintln!("gap: skipped {bytes_skipped} bytes ({cause})");
            reset_per_process_state();
        }
    }
}
eprintln!("{gap_count} gap(s) in recording");
```

### Scope-doc surface additions

Each crate's scope doc gains an entry under the public API table:

- `rizer-trace-events`: `event_stream(bytes: &[u8]) -> EventStream<'_>`,
  `StreamItem<E>`, `FramingError`.
- `rizer-fprof`: `iter_events(bytes: &[u8]) -> EventStream<'_>`;
  re-exports `StreamItem` and `FramingError` from
  `rizer-trace-events`.

### Oracle and fixture coverage

Per ADR 0008, both crates extend their oracle / fixture sets to
cover:

- A truncated-at-header fixture: file ends mid-header.
- A truncated-at-body fixture: declared size exceeds remaining bytes.
- A corrupt-op-byte fixture: `0x02` where an op byte is expected.
- A mid-payload corrupt fixture: valid frames, then several bytes
  overwritten with junk, then more valid frames. The oracle
  records: events before the gap, one `Corruption` item, events
  after the gap.

Fixtures are regenerated via `cargo xtask gen-fprof-fixtures` and
`cargo xtask gen-trace-events-fixtures` respectively (or folded
into the existing oracle xtask if the crates already have one).
The resync path is not directly differentially testable against OTP
(OTP's reader halts on framing error); the fixtures are
constructed inputs, not OTP-generated oracles. The oracle crates
tests cover the happy path and per-payload error variants; the
resync fixtures cover the recovery behaviour specific to this ADR.
