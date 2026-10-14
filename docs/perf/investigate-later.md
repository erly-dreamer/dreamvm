# Performance leads to measure

This is a short queue for plausible implementation improvements that do not yet
have enough evidence to schedule. It is not a campaign log. Current baselines
live in [status.md](status.md), durable work lives in
[the project backlog](../process/backlog.md), and completed investigations live
under [experiments/](experiments/).

Before taking a lead from this page:

- verify that the described code path still exists;
- name the maintained workload that exercises it, or add one to
  [subsystem-measurements.md](subsystem-measurements.md);
- profile before changing the implementation;
- compare the change on a quiet host with instruction counts and the relevant
  allocation or contention evidence; and
- move accepted work to the backlog or a design document.

## Atom-table UTF-8 length checks

`dreamvm-atom-table/src/lib.rs::AtomTable::intern` and `existing` count every
name's Unicode codepoints before lookup, including short already-admitted
names. A valid Rust string of at most 255 bytes necessarily fits the
255-codepoint cap. The canonical `erly-symbols` string constructor already
uses a byte-length guard before counting. This is a verified medium-priority
per-call cost on admission and read-only lookups, including scheduler `whereis`
and native atom operations; net performance of adding a branch is unmeasured.

Candidate: count only when `name.len() > 255`. Keep `intern`'s full character
count inside that branch so `NameTooLong.len` remains exact, and use the
corresponding short-circuit predicate in `existing`. Preserve acceptance of
255 multibyte codepoints even when their byte length exceeds 255, and reject
256 codepoints with no table mutation.

Use the crate's `intern_existing/4096` and `existing_lookup/4096` benchmarks,
extended with very short names, 255-byte names, valid longer multibyte names,
and invalid over-cap names. Include populated tables and threaded lookups.
Freeze the candidate and a crate-owned fixed-work harness before measurement;
compare matched release A/A, then at least seven pinned interleaved A/B runs,
reporting median instructions, cycles and CPU time. Check both eliminated
scans and branch overhead on short names. Adopt a faster or equal and clearer
result; record a measured rejection in the owning performance ledger otherwise.
This candidate has not been compared against current code and is not rejected.

## Raw BIF arguments clone `Term`

Generated synchronous BIF wrappers clone arguments decoded as an owned `Term`.
The macro also supports `&Term`, which borrows from the dispatch slice. A hot
native boundary that accepts several raw terms may therefore pay avoidable
reference-count traffic before its own work begins.

Measure a named BIF or compatibility facade with allocation and instruction
counts. Prefer borrowed arguments only where the borrow cannot escape dispatch;
do not make the public ABI lifetime-heavy merely to remove an unmeasured clone.

## Hash-backed ETS cursor walks

`next` and `prev` over hash-backed ETS tables scan the table to find the next
key. Repeating that operation for a full traversal can turn one walk into
quadratic work. Add an ETS or QLC subsystem row before choosing an index.

Any replacement must preserve the table's continuation semantics while keys
are inserted and removed. A faster benchmark with different traversal behavior
is not a valid result.

## Capacity for general binary construction

The general `bs_create_bin` path starts with an empty `BinaryBuilder`, while
`bs_init_writable` and private append paths already carry useful capacity or an
existing buffer. Pre-sizing the general builder might remove reallocations for
large, multi-segment binaries.

Profile a real binary-construction workload first. Size operands are dynamic,
and pre-evaluating them must not change error precedence, segment evaluation
order, or `system_limit` behavior. This is not a mechanical `with_capacity`
change.

## `binary:copy/2` large-result stall in one assembled shape

The Rustler-through-DREAM ported-NIF executable did not complete
`binary:copy(<<104, 1>>, 2048)` within ten seconds, while a count of 1025
completed with process startup in about half a second. The hand-DREAM ported
executable completed the 2048 case in about the same time. This was isolated
while building the default-unbounded ETF oracle: Rustler safe/trusted decoding
of the already-built 2048-level input completed quickly, so the observation is
not evidence of a decoder regression.

Reproduce this outside the fixture and profile the 4096-byte result boundary
before scheduling work. Compare the two assembly shapes and nearby input
lengths; preserve OTP byte-exact results and error behavior. The ETF oracle
uses a compile-time binary literal so this separate construction lead cannot
mask decoder parity.

## Box allocation accounting in arena GC

Physical-word heap accounting keeps a two-`usize` generation record for every
process-local boxed allocation: 16 bytes per record on the supported 64-bit
targets, before spare `Vec` capacity. Box-bearing collections also retain a
temporary address vector and build a hash set while reconciling live boxes with
their allocation generations. The pure-cons allocation path does neither.

Measure this bookkeeping on a maintained box-heavy workload before changing
the ownership design. Record allocation counts, peak memory, and collection
instructions separately; the existing correctness and full-gate coverage does
not establish that the overhead is immaterial. A useful experiment should
compare current generation-accurate accounting with an instrumented baseline,
not remove provenance or recursively guess reachable sizes.

## Closure sharing across repeated sends

`FunClosure` is immutable, but its environment contains owned terms that take
part in process-copy and garbage-collection rules. Repeatedly sending the same
closure may duplicate more state than necessary. The existing
`dreamvm-term` closure benchmark is a starting point, not evidence for changing
ownership.

Measure both never-sent closure construction and multi-hop sends. A lazy
detach-on-first-send design is worth considering only if it improves the latter
without charging the common construction path or weakening process isolation.

## Cold module loading

The maintained subsystem rig has no row for cold file, archive, and module
loading. Older profiles implicated loading, disassembly, and lowering, but they
predate later loader work and are not a current optimization basis. Add the
missing row described in [subsystem-measurements.md](subsystem-measurements.md)
before selecting a loader change.

## Earlier rejections to re-verify

These changes were rejected before 2026-10-13, mostly for missing a fixed
improvement threshold that no longer applies. Their numbers below are the
original measurements, not re-verified against current code. Re-measure each
against the current code before deciding it; record the result in
[`rejected/`](rejected/README.md) only after that.

### Complete borrowed native loop regions

Generated native code ran a whole admitted counter loop (checked small-integer
arithmetic, frame transitions, and the same-function backedge) inside one
borrowed Dispatcher invocation, crossing back to the Dispatcher only for each
effect-capable `CallExt` and for exceptions or exit, behind the default-off
`dreamvm-jit-cranelift/borrowed-loop-jit` feature. Unverified 2026-10-12
measurement: the `perf-subsystems.sh` `counters_add` row (four workers,
3,000,000 additions each), three interleaved pairs against the default
release, cut median whole-command CPU from 17,494 ms to 14,898 ms (-14.84%)
at one scheduler on CPU 2 and by 23.28% at four schedulers on CPUs 0-3. The
append and regression-control rows were not run. It was rejected for missing
20% at one scheduler, and its source was deleted.

### Direct tail staging for message graph copy

When copying a message's term graph, the candidate fed the lexical graph
trace straight into the canonical destination tail writer, removing the
intermediate `PreparedTermBuild` node, value, and placement plan for tuple,
cons, pid, and reference graphs (`dreamvm-term`
`region_set/storage/direct_copy.rs`). Unverified 2026-10-11 measurement: three
interleaved release pairs on CPU 2: `ring:run(1000, 750000)` total CPU -2.69%,
instructions -2.06%, cycles -2.78%; `ping_pong_bench:run(300000)` total CPU
+0.22%, instructions +0.49%, cycles +0.51%. It was rejected for missing a 5%
ring improvement, and its source was deleted.

### Exact 32-bit big-endian bit-match command

The shared bit-match command engine recognized the command pair
`EnsureAtLeast(size 32, unit 8)` followed by an unsigned big-endian 32-bit
`Integer` on a byte-aligned cursor, and read one `u32` directly; anything else
took the generic engine. It added no native ABI, so the interpreter, AOT, and
JIT all used it. Unverified 2026-08-02 measurement on the
`jit_bitmatch:sum32/2` fixture (a 1 MiB binary walked 64 times, 16,777,216
fields), nine alternating rounds with a zero-iteration run subtracted:
interpreter instructions -0.05%, JIT instructions -0.15%, JIT cycles -12.79%.
It was rejected because instructions barely moved.

### Packed-atomic wake word for arrival ingress

The candidate kept the arrival-ingress lifecycle but packed the wake tag and
generation into one atomic word instead of keeping wake state under the
ingress mutex. Unverified 2026-08-11 measurement on isolated stage-and-drain
loops: instructions +2% to +3% on every remote and burst row, loop time from
-1.76% to +1.12%, and no requested-byte or memory gain. It adds a second
synchronization path beside the mutex. Re-measure only if ingress wake
handling shows up in a messaging profile.

### Allocation index layouts in dreamvm-alloc

Three address-index layouts were measured on 2026-10-09 as the CPU overhead
of the installed observer against an uninstalled build on the ring workload,
each in its own run, so the comparisons between them are directional only.
The index layout in place then cost 13.22% CPU and 11.71% instructions.

- Grouped account retention: one account handle per active origin and shard,
  with entries holding an equality key and size instead of their own handle.
  12.27% CPU, 12.92% instructions.
- Dense reusable accounting slots: per-shard vector slots in place of a second
  map from origins to accounts. 11.06% CPU, 11.87% instructions. The current
  index has no such second map; confirm whether the idea still applies.
- Flat address table: a `System`-allocated flat table in place of the hashbrown
  map, entries keeping their account handles. 13.39% CPU, 10.70% instructions.

The index has since gained per-thread counter stripes and backend resizes, so
re-measure against the current code with the crate's fixed-work bench and an
integrated workload before deciding.

## Work owned elsewhere

- Boxed-term allocation and build arenas are owned by
  [term-build-arena.md](../design/term/term-build-arena.md) and the project backlog.
- Shared byte-aligned sub-binaries are owned by
  [arc-b-refc-binaries.md](experiments/arc-b-refc-binaries.md) and the backlog.
- Gate-2 JIT coverage and process-row work are owned by their design documents
  and ranked backlog lanes.
- Atom-table shard locks and the cross-scheduler inbox need a new contention
  profile before reopening. Existing profiles did not find them significant.
- Distribution send copying is an erly-owned seam already recorded in the
  backlog.

## Leads retired by current code or measurement

Do not reopen these from an old run note alone:

- ETF encode and decode now walk DREAM terms directly. The old intermediate
  `erly_etf::Term` codec lead is obsolete.
- The large `MakeFun3` instruction payload is boxed and an instruction-width
  test guards the result.
- Dense integer `select_val`, keyed ETS selection, match-spec caching, local PID
  keys, signal scans, process BIF context setup, and external-call lookup have
  all received their targeted changes.
- Per-instruction cost sidecars and hot/cold instruction splitting regressed or
  failed to justify their added complexity in measurement.
- A manually maintained per-process "has resources" flag was rejected because
  a missed update can leak resources. Revisit resource-drop cost only with a
  safe discriminator and a fresh profile.

New evidence can reopen a lead. A dated claim that its old implementation still
exists cannot.
