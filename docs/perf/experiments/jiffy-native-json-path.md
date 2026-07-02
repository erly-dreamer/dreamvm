# Jiffy native JSON path

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, strong-MAYBE
promoted -- full record: `docs/perf/runs/zeek-triage-2026-07-02.md`). JSON is a
WEIGHTED CLASS in the ADR-0019 app-latency basket, which makes this the rare
long-tail item with a gated meter. PRECONDITION before any work: confirm the
basket's JSON actually routes through the jiffy compat crate (vs Jason's pure
Erlang or OTP `json`) -- if it does not, re-file this against whichever decoder
the gate actually exercises. The lever itself (decode/encode straight between
bytes and `Term`, skipping the `serde_json::Value` intermediate tree both ways)
is sound and safe-Rust.

## Status

Research candidate. The current jiffy compatibility layer is correct and simple,
but it pays for an intermediate JSON value tree.

## Current shape

`dreamvm-bif-jiffy/src/decode.rs` parses JSON into `serde_json::Value`, then
converts that value tree into Dream terms. `encode.rs` converts Dream terms into
`serde_json::Value`, then serializes the value tree to a string.

That means JSON-heavy code pays for:

- a full `serde_json::Value` tree
- term-to-value or value-to-term traversal
- vectors for arrays and object pairs before constructing Erlang lists or maps
- map pair sorting where Dream map ordering requires it

## Candidate experiments

### Direct decoder into Dream terms

Implement a serde visitor or custom parser path that constructs Dream terms
directly. Arrays can build list spines, objects can accumulate map pairs, and
numbers can choose the correct integer or float representation without storing a
`Value` first.

Expected upside: medium to high for JSON-heavy workloads.

Risk: medium. Jiffy option behavior, duplicate keys, invalid number handling, and
binary/string output modes need tests.

### Direct encoder from Dream terms

Serialize borrowed Dream terms directly into an output buffer. Avoid building a
`serde_json::Value` for objects, lists, binaries, atoms, and numbers.

Expected upside: medium for encode-heavy paths.

Risk: medium. Jiffy-compatible escaping and option handling must stay exact.

### Optional SIMD backend

After the direct path is correct, evaluate a feature-gated SIMD JSON backend for
large inputs. Keep the portable serde path as the default unless the SIMD backend
proves a material win and its input ownership requirements fit DreamVM terms.

Expected upside: medium on large JSON, unclear on small JSON.

Risk: medium to high because some SIMD parsers require mutable input buffers and
have different lifetime or feature constraints.

## Fastest-period track

The fastest maintainable variant is:

- direct term decode and encode
- exact output buffer reservation where cheap
- feature-gated SIMD parse for large binary inputs
- no unsafe code in DreamVM unless a dependency internally uses it behind its
  own audited API

## Attribution plan

Add benches for:

- small object payloads
- large arrays of objects
- nested maps and lists
- binary-heavy string values
- integer-heavy numeric payloads

Run both encode and decode, with allocation counts if practical. Only promote a
SIMD backend after the direct portable path has its own baseline.

Success criteria:

- fewer allocations than the `serde_json::Value` bridge
- visible encode and decode win on medium and large payloads
- no option-parity regression against existing jiffy tests

## Notes

This should remain isolated to the jiffy crate. It does not need to change the
general term representation, although shared binary backing would improve string
and binary outputs later.
