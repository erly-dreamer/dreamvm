# Decode packet borrowed parse

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). CAUTION carried from
project history: a past decode_packet REWRITE passed per-crate diff + gate yet
broke Phoenix/Bandit -- this pull is explicitly NOT a parse-logic rewrite, only
an input borrow (`&[u8]` instead of a whole-subject `Vec<u8>` copy). Parse
logic, `{more, Need}` partial-packet semantics, badarg ordering, and every
returned term stay byte-identical to OTP (differential oracle). Validate with
full workspace + the acceptance suite, not per-crate tests.

## Status

Research candidate. This is a focused safe Rust BIF cleanup with clear socket
workload attribution.

## Current shape

`erlang:decode_packet/3` in `dreamvm-bif-erlang/src/decode_packet.rs` copies the
whole binary input into a `Vec<u8>` before parsing. Many packet modes only need
to inspect the input, find a delimiter or length boundary, then return packet and
rest terms.

Output terms still need to be allocated today. The avoidable part is the input
copy before parse.

## Candidate experiments

### Borrow input for all packet modes

Parse against `&[u8]` from the incoming term view. Keep nil-as-empty handling,
badarg behavior, and option parsing unchanged.

Expected upside: medium for socket packet modes and line-oriented protocols.

Risk: low. The parser only needs the input for the duration of the BIF call.

### Faster line and delimiter scans

Use a dedicated byte search for line modes and delimiter modes. Start with safe
standard-library scanning; add a direct dependency such as `memchr` only if
benchmarks show delimiter search remains hot after the input copy is gone.

Expected upside: medium for `{packet, line}` and text protocols.

Risk: low.

### Return views after binary sharing lands

Once byte-aligned binary views exist, return packet and rest as shared views into
the original binary where OTP would avoid copying.

Expected upside: high for large socket buffers.

Risk: medium because it depends on term representation and lifetime work.

## Fastest-period track

The maintainable safe path should be enough for the first stage. Later options:

- SIMD delimiter search behind platform gates
- retained network buffers feeding packet decode directly
- integration with a future `bytes::Bytes` or `Arc<[u8]>` binary backing

## Attribution plan

Add benches for:

- `raw`, sized 1, sized 2, sized 4
- `{packet, line}` with short and long lines
- HTTP-ish request lines and headers
- partial packets that return `{more, Need}`

Success criteria:

- input copy disappears from allocation counts
- line and sized modes improve on medium and large buffers
- tiny packet modes do not regress materially

## Notes

This is a sibling of [[experiments/binary-bif-borrowed-inputs]], but it deserves
its own note because socket packet parsing has a different workload and
benchmark shape.

The socket receive side is tracked separately in
[[experiments/socket-port-receive-pipeline]], since active delivery, receive
buffers, owner cleanup, and port accounting involve different runtime seams.
