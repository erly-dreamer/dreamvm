# Binary BIF borrowed inputs

## Triage note (2026-07-02 pull)

Pulled 2026-07-02 from `origin/zeek/perf-ideas` (reviewed, PULL tier -- full
record: `docs/perf/runs/zeek-triage-2026-07-02.md`). Corrections/sharpening:
(1) This is an INPUT-BORROW pass only, not a scan-logic rewrite; keep the scan
logic byte-identical. (2) arc-B (`Boxed::Binary` over `Arc<[u8]>`) has SHIPPED
since this was written, so borrowing the subject slice for the call lifetime is
now the natural shape -- this is the cleanup arc-B set up. (3) The
"return shared views from split/part" tail can now use the same checked private
window as Rustler sub-binaries and binary matching -- sequence it after the
borrowed-input measurements so attribution stays clear.
(4) Pair with [[decode-packet-borrowed-parse]] in one sweep; gate on full
workspace + acceptance (serving path), not per-crate tests.

## Status

Research candidate. This is a safe Rust BIF-adoption and measurement pass over
the implemented shared-window term representation.

## Current shape

Several `binary:*` BIFs copy binary operands into owned `Vec<u8>` values before
scanning them. The obvious sites are in `dreamvm-bif-erlang/src/binary_mod.rs`:

- `binary:match/2,3`
- `binary:matches/2,3`
- `binary:split/2,3`
- `binary:replace/3,4`
- `binary:encode_hex/1,2` and `binary:decode_hex/1`
- range and list conversion helpers
- longest-common-prefix style scans

Raw pattern handling also copies patterns into `Vec<Vec<u8>>` and builds an
`AhoCorasick` automaton per call. The compiled-pattern magic-ref path already
exists, so the near-term target is call-lifetime borrowing and single-pattern
fast paths, not a new regex-like cache.

## Candidate experiments

### Borrow subject and pattern slices

Refactor helpers to operate on borrowed `&[u8]` slices from the incoming term
view. Allocate only returned terms and required replacement output.

Expected upside: medium to high for large binary searches, header parsing, HTTP
line scanning, and binary-heavy string manipulation.

Risk: low to medium. The helper lifetime is confined to the BIF call, but error
paths and options still need OTP parity.

### Single-pattern fast path

When the pattern argument is a single binary, use a simple byte search path
before building an automaton. A safe implementation can use the standard slice
windows path first, then evaluate a battle-tested search dependency only if the
benchmark identifies that as the next bottleneck.

Expected upside: medium for common `binary:match(Bin, <<":">>)` and delimiter
scans.

Risk: low. The multi-pattern path remains the correctness reference.

### No-vector first-match path

`find_matches` returns a `Vec<(usize, usize)>` even when `binary:match/2,3` only
needs the first match. Add a first-match helper that returns one optional span
without allocating the result vector. Keep the existing global path for
`matches`, `split`, and `replace`.

Expected upside: low to medium. It targets very frequent small delimiter checks
where allocation overhead can dominate the actual scan.

Risk: low. The helper can share the same compiled-pattern engine and tests.

### Raw pattern compile threshold

The raw-pattern path builds an Aho-Corasick automaton per call. For one short
pattern, benchmark `memchr` or `memmem` before automaton construction. For many
patterns, keep Aho-Corasick as the correctness and performance reference.

Expected upside: medium for one-byte and short delimiter scans.

Risk: low to medium. Longest-match semantics still matter when the input is a
pattern list.

### Compiled-pattern borrow instead of clone

Audit compiled-pattern magic-ref lookup. If the BIF only needs the compiled
automaton during the call, borrow the payload from the term instead of cloning
an owning handle.

Expected upside: low to medium. This mostly reduces small-call overhead.

Risk: low if the term remains alive for the whole call.

### Tie-in to shared binary views

Use `Term::binary_subrange` to return sub-binary views for split and part-like
outputs where OTP would avoid copying. Preserve OTP's through-64-byte copy
threshold and the larger retained-root size reported by
`binary:referenced_byte_size/1`. This remains sequenced after the borrowed-input
pass because input borrowing is simpler and measurable on its own.

Expected upside: high for split-heavy large binaries.

Risk: medium. The representation boundary is already covered across term, ETF,
Rustler, destination copy, and match contexts; the remaining risk is exact BIF
range/error behavior and retained-memory posture.

## Fastest-period track

After the safe borrowed path:

- feature-gated SIMD kernels for large hex encode and decode
- platform-gated delimiter scans for very large buffers
- retained frame buffers for distribution decode feeding binary BIFs

These should stay behind portable fallbacks. The first expected win is removing
unneeded copies, not writing custom unsafe kernels.

## Attribution plan

Add Criterion benches around:

- `binary:match` and `binary:matches` on large subjects
- single delimiter vs multi-pattern scans
- first-match no-allocation path
- `binary:split` with small and large outputs
- `binary:replace` with short replacement
- hex encode and decode on 64 B, 4 KiB, and 1 MiB inputs

End-to-end probes:

- HTTP-ish header parse using `decode_packet` and binary scans
- distribution payload parsing if the native ETF path exposes retained binaries

Success criteria:

- borrowed-input path removes the subject copy in profiles or allocation counts
- no regression for tiny binaries
- multi-pattern correctness remains pinned against current tests

## Notes

This experiment no longer owns the broad binary representation. It measures
borrowed inputs first, then adopts the checked shared subrange at the named BIF
return sites.
