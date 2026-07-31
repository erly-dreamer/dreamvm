# 0018: probe() convention across file-reading crates

Status: Accepted
Date: 2026-05-12

## Context

A downstream operator toolkit's umbrella TUI (`erly-tui::detect_format`) dispatches a
file to the right viewer by calling each format crate's full `parse()`
in turn and returning the first success. This works today only because
the format families happen not to silently accept each other's bytes
-- but that is accident, not design. Any parser change that makes error
handling more lenient can silently change detection behaviour. Full
parse on a large file (fprof trace, crashdump) is expensive when the
goal is identification, not analysis.

The toolbox has 14 file-reading crates in the bytes-level domain
this ADR applies to:

- `erly-beam-format`, `erly-boot-script`, `erly-cprof`,
  `erly-crashdump`, `erly-dets`, `erly-disk-log`, `erly-eprof`,
  `erly-erl-term`, `erly-etf`, `erly-ets-snapshot`, `erly-fprof`,
  `erly-gleam-cache`, `erly-msacc`, `erly-trace-events`

Two crates fall outside the bytes-level probe shape and document
themselves as out-of-domain instead: `erly-erl-ast` (entry point
takes `erly_etf::Term`, not raw bytes -- consumers run `erly-etf`'s
probe first, then decode and hand the term to `erly-erl-ast`) and
`erly-ttb` (TTB sessions are directory-based; `open` takes a
directory path, not a byte slice).

More file-reading crates are anticipated. Every multi-format tool (TUI viewer, CLI
inspector, forensic script) needs cheap, reliable format detection.

**Format-family collisions** make ad-hoc per-crate probes unreliable
without a shared convention:

- **ETF-based** (`erly-cprof`, `erly-msacc`, `erly-boot-script`,
  `erly-etf` raw files): all begin with the ETF version byte `0x83`
  (131 decimal; `VERSION_MAGIC` in `erts/emulator/beam/external.h:84`).
  The outermost term tag follows at offset 1.
- **Op-framed binary** (`erly-fprof`, `erly-trace-events`): a 5-byte
  frame header `[Op, S0, S1, S2, S3]` where Op is 0 (ETF body) or 1
  (drop count). Both formats share this framing; disambiguation requires
  inspecting the ETF body of the first frame.
- **Text** (`erly-crashdump`, `erly-eprof`, `erly-erl-term`):
  distinct ASCII prefix patterns; no collision with each other or with
  binary families.
- **IFF container** (`erly-beam-format`): `FOR1....BEAM` magic (bytes
  0-3 `FOR1`, bytes 8-11 `BEAM`); no collision.
- **Proprietary binary with header magic** (`erly-dets`,
  `erly-disk-log` / `erly-ets-snapshot`): distinct fixed-width
  headers; no collision within this group or with other families.
- **Length-prefixed serde encodings** (`erly-gleam-cache`):
  `bincode` legacy framing, distinguished by the shape of the first
  few fields rather than by magic bytes; no collision.

Without a convention, each multi-format consumer re-invents detection,
and invariants (e.g. mutual exclusion within a format family) go
unenforced across the workspace.

## Decision

Every file-reading crate in the workspace exports:

```rust
pub fn probe(bytes: &[u8]) -> bool
```

The function returns `true` if the bytes are consistent with this
crate's format; `false` otherwise. It never panics on user input.
It is sans-io (ADR 0002). It inspects only as many bytes as needed
for a bounded structural check -- at most the first kilobyte, in
practice far fewer.

**The signature is `bool`, not an enum.** Pre-1.0, no external
consumers; promoting to a richer `ProbeResult` type if a genuine
disambiguation case surfaces (e.g. a version range that needs
signalling) requires only a new ADR. The bool is the YAGNI call.

**False positives are bugs. False negatives on edge inputs are
acceptable.** A probe that returns `true` for bytes that would fail
full parse undermines multi-format routing. A probe that returns
`false` for a syntactically degenerate but technically valid input
is an acceptable limitation -- document it in the crate's scope doc.

**Mutual exclusion within format families is a discipline rule.** If
two probes in the ETF-based family both return `true` for the same
bytes, one of them is wrong. Each crate's probe must structurally
distinguish itself from every sibling in the same format family; the
implementation sweep (see Notes) must include cross-family
mutual-exclusion tests using real fixtures.

**Probe must not full-parse.** Any crate whose `probe` calls its own
`parse_bytes` is making exactly the mistake `erly-tui::detect_format`
makes. The explicit rule: probe reads raw bytes and checks structural
markers; it does not instantiate typed domain values.

**ETF-based family -- raw byte inspection.** The probe for ETF-based
crates checks the version byte (`bytes[0] == 0x83`) and then reads the
tag byte at `bytes[1]` to identify the outermost term shape. It does
**not** call `erly_etf::decode_with_prefix`. Rationale: importing the
full ETF decoder into a probe couples every ETF-based crate to the
decode path and may pull in allocation for the decoded `Term` value.
The tag byte is one byte; the family can be identified with a single
byte read plus a small match arm. Where the disambiguator requires
peeking deeper (e.g. arity of the outermost tuple), the probe reads the
raw arity bytes directly and checks them as integers. Each probe includes
a comment citing the relevant OTP tag constants (sourced from
`erts/emulator/beam/external.h` and the ETF spec).

**Op-framed family -- one frame, bounded.** Probes for `erly-fprof`
and `erly-trace-events` must first validate the frame header (Op in
{0, 1}, size plausible), then for Op==0 frames read enough of the ETF
body to identify the outermost term tag. This is more expensive than the
ETF-family case but still bounded: one frame header (5 bytes) plus the
ETF tag check (2 bytes). The asymmetry is acceptable and documented
here so implementers do not optimize it away.

`erly-fprof`'s probe validates Op==0 and checks that the outermost
term is a tuple (`SMALL_TUPLE_EXT` tag 104 or `LARGE_TUPLE_EXT` tag
105) with arity >= 4, consistent with `{trace, Pid, Tag, ...}` and
`{trace_ts, Pid, Tag, ..., Timestamp}` shapes. `erly-trace-events`'s
probe validates Op in {0, 1} without the tuple-shape check, then
confirms the ETF body (Op==0) is not an fprof-shaped tuple: if the
outermost term is a tuple with arity >= 4, this is fprof, not a raw
trace file. This ordering ensures mutual exclusion: fprof probes true,
trace-events probes false for the same bytes.

**No central orchestrator crate.** Each format crate ships its own
probe. Consumers walk them in their own preferred order. A future
`erly-probe` orchestrator that bundles all probes and handles priority
ordering remains open.

## Consequences

**Every file-reading crate gains `probe()`.** This is a workspace-wide
sweep -- see Notes for the per-crate implementation plan. Scope docs
for each crate are updated to name `probe` in the Scope section.

**Mutual-exclusion tests are required for format families.** The ETF
family test suite includes a fixture-driven test that feeds each
format's real fixture bytes through every sibling's probe and asserts
exactly one returns `true`. The op-framed family does the same.
Families without internal collisions (IFF, text, proprietary-header,
length-prefixed serde) do not need intra-family tests but must still
verify their probes return `false` for each other family's fixtures.

**`erly-tui::detect_format` is replaced.** The TUI walks probes in
a defined order (IFF first -- unambiguous; ETF-family by structural
check; op-framed by probe; text by probe; everything else) and calls
the matching crate's `parse`. The full-parse-to-detect pattern is
deleted.

**Forecloses.** A different probe signature later requires a new ADR;
this one is the workspace precedent. A probe that calls `parse_bytes`
internally violates the explicit rule stated here and must be rejected
at review. The constraint is enforced by code review, not tooling.

## Notes

Per-crate probe implementation plan. Each entry names the format
family, the byte-level check, and the structural disambiguator.

**IFF container**

- `erly-beam-format`: bytes 0-3 == `b"FOR1"` AND bytes 8-11 ==
  `b"BEAM"`. Minimum probe length: 12 bytes. No collision possible;
  no sibling distinguisher needed.

**ETF-based family** (outermost-tag disambiguation)

All check `bytes[0] == 0x83` first. Outermost tag is at `bytes[1]`.

- `erly-etf` (raw ETF file probe, if offered): `bytes[0] == 0x83`
  with no further structural constraint. Note: this probe cannot
  distinguish raw ETF from the other ETF-family crates; it is only
  useful for a tool that explicitly wants "is this any ETF?" and has
  already run the more specific probes.
- `erly-boot-script`: `bytes[0] == 0x83` AND outermost tag ==
  `SMALL_TUPLE_EXT` (104) with arity 3 (atom `script` followed by
  a 3-tuple shape). Peek bytes 1 (tag == 104) and 2 (arity == 3);
  optionally verify bytes 3-N contain an atom tag for the `script`
  sentinel.
- `erly-cprof`: `bytes[0] == 0x83` AND outermost tag is
  `SMALL_TUPLE_EXT` (104) with arity 2 (analyse/0,1 shape) or 3
  (analyse/2 shape). Does **not** validate the atom tag of the first
  element (that is parse territory).
- `erly-msacc`: `bytes[0] == 0x83` AND outermost tag is `LIST_EXT`
  (108) or `NIL_EXT` (106). The top-level msacc term is always a
  list (possibly empty) of thread maps. This is distinct from cprof
  (tuple) and boot-script (3-tuple) without requiring any deeper
  inspection.

**Op-framed family** (bounded frame decode)

- `erly-trace-events`: first byte in {0, 1} (valid Op). If Op==0:
  size field (bytes 1-4) is nonzero and plausible (<= available
  bytes); ETF body starts at byte 5 with `bytes[5] == 0x83`;
  outermost tag at `bytes[6]` is **not** `SMALL_TUPLE_EXT` (104)
  with arity >= 4 (that would be fprof). Drop-only files (Op==1
  on the first frame) probe `true` for trace-events, `false` for
  fprof.
- `erly-fprof`: Op==0 (first byte == 0); size field (bytes 1-4)
  nonzero and plausible; ETF body at byte 5 starts with `0x83`;
  outermost tag at `bytes[6]` == `SMALL_TUPLE_EXT` (104) with arity
  (byte 7) >= 4 -- consistent with `{trace, Pid, Tag, ...}` or
  `{trace_ts, Pid, Tag, ..., Ts}`.

**Text formats** (ASCII prefix check)

- `erly-crashdump`: `bytes.starts_with(b"=erl_crash_dump:")`. The
  sentinel is the mandatory section tag from the crash dump writer
  (`erts/emulator/beam/erl_init.c`).
- `erly-eprof`: valid UTF-8 AND first non-blank line starts with
  `"****** Process "` or `"FUNCTION"`. These are the two mode
  sentinels from `eprof`'s text output.
- `erly-erl-term`: valid UTF-8 AND first non-whitespace byte is in
  the set of legal Erlang term starters: `{`, `[`, `"`, `'`, a digit,
  or an atom-start lower-case ASCII letter. This is a weak probe --
  many text files would match -- so consumers should run it last.

**Proprietary binary with header magic**

- `erly-dets`: bytes 4-7 == `0x00ab_cdef` big-endian (the `?MAGIC`
  cookie from `dets.hrl:33`). The first four bytes are the freelist
  file-position pointer per `dets_v9.erl:474`; the magic cookie
  follows. Minimum probe length: 8 bytes.
- `erly-disk-log`: bytes 0-3 == `0x0102_0304` big-endian (the
  `?LOGMAGIC` constant from `disk_log.hrl:47`). Minimum probe
  length: 4 bytes.
- `erly-ets-snapshot`: wraps `erly-disk-log` framing; probe
  delegates to the disk-log check (same 4-byte magic) and adds the
  ETS-specific header shape check in the first segment body. The
  disk-log magic is sufficient for the probe; the ETS shape check
  is parse territory.

**Length-prefixed serde encodings**

- `erly-gleam-cache`: a Gleam `.cache` is a `bincode`
  `legacy()` encoding of the compiler's `ModuleInterface`, with no
  magic bytes at all. (It was Cap'n Proto packed through Gleam
  1.15; 1.16.0 replaced the schema with serde outright.) The probe
  reads the framing of the first three fields, which are a `String`,
  a three-variant enum, and another `String`: a name length in
  1..=4096, a name over the Gleam module-path alphabet
  (`[a-z0-9_/]`), an origin discriminant in 0..=2, and a package
  length that is plausible and fits the remaining input. Four
  constraints in the first dozen bytes is a reasonable
  distinguisher, but it is still a router rather than a validator;
  consumers should run this probe after all other binary-format
  probes.

**TTB** (`erly-ttb`): out of domain for the bytes-level probe shape.
TTB sessions are directory-based -- the `open(path)` entry point takes
a directory containing metadata + per-node trace data files, not a
single byte slice. A directory-aware probe is a different shape
question and is left open for a follow-up if a real consumer surfaces
the need.
