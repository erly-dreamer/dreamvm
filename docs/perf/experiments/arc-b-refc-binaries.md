# arc B -- refcounted binaries (`Boxed::Binary` -> `Arc<[u8]>`)

- **Lever**: give the plain binary an `Arc<[u8]>` backing so >64B binaries and their
  sub-binaries move by refcount, not byte-copy (OTP's refc-binary model). Two payoffs:
  (1) its OWN perf win -- every sub-binary and every match-start currently COPIES; and
  (2) it is the **confirmed prerequisite for arc A** (the non-atomic intra-process
  refcount) -- `arc-a-refcount.md` proved a blanket `Arc<Boxed>`->`Rc` is unsound
  because `deep_copy_word` shares a large binary's `Arc<Boxed>` cross-thread; giving
  the BYTES their own atomic `Arc<[u8]>` decouples them so the `Boxed` WRAPPER can be
  `Rc`.
- **Status**: **B-1 LANDED 2026-07-02** (`Boxed::Binary(Vec<u8>) -> Arc<[u8]>` +
  the `bs_start_match` zero-copy share). B-2 (offset-sharing sub-binaries) + the arc-A
  follow-on remain.
- **Branch**: `perf/arc-b-refc-binaries`.

## What LANDED (B-1, 2026-07-02)

- `Boxed::Binary(Arc<[u8]>)` -- contained to dreamvm-term (~10 rep sites). `ReprView::
  Binary` stays `&[u8]` (read sites transparent via Deref); `ReprViewMut::Binary` ->
  `&mut Arc<[u8]>` (no consumer -- exhaustiveness only); `ReprOwned::Binary` stays
  `Vec<u8>` (one `to_vec()` at that owned edge; phash2/checksum/binary_builder
  consumers unchanged). `Term::binary(Vec<u8>)` keeps its signature (one copy at
  construction). `deep_copy_boxed` now SHARES small-binary bytes (Arc bump, was a Vec
  copy); the byte-aligned WHOLE-binary demote in `Term::bitstring` shares directly.
- **`bs_start_match` zero-copy**: new `tagged::binary_arc` / `Term::as_binary_arc`
  (clone the inner `Arc`, no byte copy); `start_match` shares the subject's `Arc<[u8]>`
  into the (already-`Arc`) match context instead of `Arc::from(&[u8])` copying it every
  match start. A 1 MB binary parsed field-by-field paid one full copy per start; now
  zero.
- Validated: workspace 632/0 (the rep change), dreamvm-interp suite green, and a
  binary-match + `split_binary` differential BYTE-IDENTICAL to OTP 29 (1000000 both).

## Current state + the cost

`Boxed::Binary(Vec<u8>)` is a UNIQUELY-OWNED `Vec<u8>` (`tagged.rs:192`). The
bit-binary sibling `Boxed::BitBinary` ALREADY carries `Arc<[u8]>` (`bit_binary.rs:54`,
with a `data() -> &Arc<[u8]>` accessor) -- **the plain binary is the odd one out, and
BitBinary is the working precedent to follow.** Two measured-by-code costs:

- **Every byte-aligned sub-binary copies.** `binary:part/2`, `split_binary/2`, a
  match-context tail -- OTP returns a zero-copy sub-binary (offset+len into the shared
  refc bytes); DREAM `to_vec()`s the slice into a fresh `Boxed::Binary`
  (`term.rs` `Term::from_boxed(Binary(data[start..end].to_vec()))`).
- **`bs_start_match` copies the WHOLE subject twice** on every match start (the binary
  pattern-match entry -- hot in any protocol/parser/HTTP path).

`ONHEAP_BINARY_LIMIT` (=64, OTP's `ERL_ONHEAP_BINARY_LIMIT`, `erl_bits.h:167`) is
already named at `tagged.rs:854/870` and already gates the large-binary Arc share in
`deep_copy_word` -- so the >64B "should be refc" boundary is already in the code.

## Why it is more tractable than "L" first looks

`Boxed::Binary` has only ~10 direct rep-match sites (non-test), almost all IN
`dreamvm-term` (term.rs construct, tagged.rs clone/repr-view, repr_view.rs,
arena_kernel.rs). READ sites go through `ReprView::Binary(&[u8])` -- a slice, so
`Arc<[u8]>` derefs transparently (the same property that made the arc-A inline-tuple
change bounded: ~1847 tuple read sites were transparent through the slice view). So the
core representation change is bounded; the perf WINS are in the CONSUMER paths that
today copy (sub-binary, `bs_start_match`) and would instead share/offset.

## The consumer is ALREADY `Arc<[u8]>`-ready (de-risks B-1)

`BinaryMatchContext` (`match_context.rs:21-27`) ALREADY holds its base bytes as
`Arc<[u8]>` and spawns sub-binaries (`BitBinary`, also `Arc<[u8]>`) that alias the
base WITHOUT copying -- "no `unsafe`, no per-field clone of the underlying bytes." So
the whole binary-MATCH consumer surface is already zero-copy over `Arc<[u8]>`. The
ONLY reason `bs_start_match` still copies is that the SOURCE `Boxed::Binary` is a
`Vec<u8>`, so match-start must `Arc::from(&vec)` to hand the context its `Arc<[u8]>`.
Make `Boxed::Binary` carry the `Arc<[u8]>` and match-start SHARES it directly -- zero
copy, no new consumer code. This means **B-1 is the real fix and B-0 is likely
unnecessary** (do not build the interim one-copy; go straight to the backing change,
whose consumer is already in place).

## Increments (ordered)

- **B-1 (L) `Boxed::Binary(Arc<[u8]>)` -- the load-bearing change.** Change the
  backing (follow the `BitBinary` sibling). Update the ~10 rep sites; construction
  takes `Arc<[u8]>` (or `impl Into`); `ReprView::Binary` stays `&[u8]` (read sites
  transparent). Two immediate payoffs the moment it lands: (i) `bs_start_match`
  SHARES the `Arc<[u8]>` into the already-`Arc`-based match context (zero-copy
  match-start, no consumer change); (ii) `deep_copy_word`'s large-binary arm shares
  the `Arc<[u8]>` (already atomic, Send+Sync) inside a fresh outer box -- the exact
  decoupling arc A needs.
- **B-2 (M) zero-copy sub-binaries.** `binary:part`/`split_binary`/match-tail return a
  sub-binary VIEW (shared `Arc<[u8]>` + offset + len) instead of a copied `Vec`. This
  is where the sub-binary win lands. Must stay BEAM-faithful: `binary_to_list`,
  `size`, equality, and ETF/`term_to_binary` observe the same bytes; a sub-binary that
  outlives a huge parent pins it (OTP's known refc-binary trade -- match OTP, do not
  "fix").
- **B-3 (M) thread the backing through the boundary surface** the investigate-later
  note names: sub-binary / match-context / ETF / NIF / ETS-key / send. Each is a
  differential-tested (ADR 0008) surface.

## Relationship to arc A + validation

B-1 is the unblock for arc A: once the bytes are `Arc<[u8]>`, the `deep_copy_word`
large-binary cross-thread share is atomic-safe independently of the `Boxed` wrapper's
refcount, so the wrapper is free to become non-atomic `Rc` (arc A's 5-site change).
So the combined dedicated effort is **arc B (B-0..B-3) THEN arc A's `Arc`->`Rc` THEN
the TSan/loom data-race gate** (`arc-a-refcount.md`). Validate arc B on its own with
a binary-parse bench (sub-binary-heavy + a `bs_match` protocol decode) A/B'd both
collector flips, plus the full differential vs OTP 29.0.1 (binary semantics are
BEAM-visible: sub-binary pinning, `iolist`/`refc` observability via
`erlang:binary_referenced_byte_size`-style probes).
