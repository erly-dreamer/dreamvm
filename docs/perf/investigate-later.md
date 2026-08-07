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
