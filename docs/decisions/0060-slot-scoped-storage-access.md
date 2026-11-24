# 0060: Qualify process storage per segment and per mint

Status: Accepted
Date: 2026-10-18

Amends: ADR 0041 (`execution-word-v1` projection sentence only). Clarifies:
ADR 0041 (`region-set-v1` hot-path contract) and ADR 0049 (the audited B5
module hosts the segment). Production replacement follows ADRs 0048 and 0051.

Relates to: ADR 0013 (tagged word, unchanged), ADR 0058 (interop and
performance together), ADR 0059 (run lease custody), and the
[runtime operation costs](../design/runtime-operation-costs.md) boundaries (the
historical S2 design note is retired in Wave 6 and retained in Git history).

## Context

ADR 0041 makes a word inert: it grants neither provenance nor lifetime, and
projection needs the owner. Its `region-set-v1` contract already states the
cost: direct projection validates range, alignment, exact object start and
shape "in owner-local O(1) work", with no lookup, lock, reference-count
operation or atomic operation. The selected operation-cost boundary says to
"open needed storage once" and reuse qualification while the scope that
establishes it remains valid.

At the accepted-decision baseline, the implementation did neither. Every
operand read reopened the B5 source:
header decode, descriptor read and validation, and layout reconstruction.
Classification upgrades the owner's term-domain `Weak` and re-resolves atoms.
Semantic projection reads the VM wire identity eagerly. External reads
re-validate immutable descriptor payloads. Construction admits each operand
word as a root and reopens the source up to three times per cons. On the
2026-10-18 attribution, this read and construction layer is 13 to 20 percent
of the ring and gen_server instruction gap, 22 percent of the parser's, and
38 percent of the per-message cost of selective receive.

The accepted-decision baseline also tested about fifteen process fields per
instruction and read three scheduler flags through a three-layer callback
after each one. That was 19 percent of the ring and gen_server gaps.

The scheduler slot already holds the process heap exclusively for a whole
dispatcher run, through one `ProcessTermScope`, and the scheduler's term lease
keeps the owner's domain alive while it runs. The facts being re-checked
cannot change except through that scope.

## Decision

### One storage segment per exclusive scope

A `ProcessTermScope` opens its owner as one `RegionSetSegment`. The opening
validates the owner's allocation, descriptor and direct layout, the owner
generation, and takes a strong edge to the owner's term domain at the first
read. While the segment exists, the only route to the mutable owner is a guard that
re-qualifies the segment when it drops. Growth, collection, moving
installation and cold-slot installation all go through that guard. Views
borrow the segment, so none survives a mutation.

### Qualification per mint, not per word

- A holder word (register, stack slot, mailbox entry, pin, BIF argument)
  entering the segment is decoded and checked once: a direct word for range,
  alignment, exact object start and shape; an external word for slot bound,
  root offset, kind and record locator. This is ADR 0041's O(1) owner-local
  check, and it catches a holder that a collection failed to rewrite.
- A child projected from a qualified object is range-checked against the live
  allocation. Its exact-start check becomes a debug assertion. Heap interiors
  are admitted when written and rewritten and validated at every relocation.
- Immediates are canonical by decode. Registry membership and small-range
  re-checks become debug assertions.
- Cold descriptor payloads are qualified at installation. Per-read payload
  re-validation becomes a debug assertion.
- Term-domain liveness is established once, when the segment takes its strong
  edge to the owner's term domain. No read performs a reference-count
  operation.
- VM wire identity remains a dynamic observation. It is read once per
  identity-bearing operation (identity compare, hash, format, ETF), lazily,
  and never by class, shape, element or immediate reads.
- Foreign-provenance words (activated literals, Fragments) keep their owners'
  qualification, per range rather than per use.

This replaces the `execution-word-v1` sentence "Projection validates an exact
object start in a live process block" with: projection of a holder word
validates an exact object start in a live process block; projection of a
child of a qualified object validates its range in that block. Every other
ADR 0041 projection requirement is unchanged. The `region-set-v1` hot-path
contract is now met rather than amended.

### Fitting construction

Direct cons and tuple cells are written under the segment: capacity is
checked against the cached young capacity, words and start bytes are written,
and the young length is published once per instruction. Register and
immediate operands are qualified as holder words and are not re-admitted as
roots. A capacity miss, a compound literal operand, or any other family takes
the existing transaction before any write, so no exit path rolls back.

### One obligations word

The interpreter keeps its per-instruction gate state behind one private
structure whose setters maintain a summary word. The dispatch loop tests that
word once per instruction and runs the complete existing checks only when it
is nonzero. The scheduler's self-request flags then become one owner-thread
cell lent to the operation facade, replacing the cross-crate action callback;
the loop tests that cell beside the word, and the yield and signal-drain
decisions move from one instruction's postlude to the next instruction's
prologue, with no work between them. The word is in place; the cell follows
the lease work.

### Accounting

Scheduler microstate transitions record their phase per home and lock only
while accounting is enabled or a reader gathers. This does not change
observable `msacc` results.

A scheduler pass reads the VM clock only for work that needs it. Timer
deadlines, receive timeouts and time BIFs keep their own clock reads, so a
virtual clock advanced within a slot is seen by the next timer or time read
in that slot; a test advances the clock and then arms a timer in one slot and
in two slots and sees the same deadline.

### Safety posture

The segment lives in ADR 0049's audited B5 module and adds no unsafe block. It
copies validated integers and re-derives the base from the live handle
through the existing header dereference. Appends reuse the existing audited
writer. ADR 0049's Miri, property and fault obligations extend to segment
open, read, append and guard re-qualification.

### Literals

An immutable literal range that collection skips and heap accounting
excludes is deferred to the collector and purge work (S5). It needs a
descriptor kind, a skip rule in collection, a pre-release literal copy on
purge, and an ADR 0049 change to the literal-origin vector. Tip currently
counts copied literals in `process_info` heap sizes, while OTP does not. That
is a BEAM-observable divergence and is recorded in the parity register.

### Evidence gates

The implementation lands with:

- counter laws on real fixtures: source openings at most one plus one per
  movement per scope, zero `Weak` upgrades from reads, zero root admissions
  per `put_list`, and zero slow prologues per instruction on a plain loop;
- a property model comparing segment reads with a fresh-open oracle across
  random reads, appends, growth, collection, moving installs and cold-slot
  reuse, and a construction model comparing segment-built and rooted-built
  heaps;
- a test-only all-slow dispatch configuration run against the interpreter,
  trace, debugger and signal fixtures, with identical output, reductions and
  yield points;
- Miri on the segment kernel, including a stale direct word rejected after
  relocation;
- the pinned-OTP differential corpus plus literal aliasing, a node rename
  followed by identity operations in the same slot, exceptions between
  `test_heap` and the last write, and trace on busy loops.

## As implemented

Two parts of the decision changed in implementation, and one measured claim
did not hold.

- **No scheduler-lease comparison.** The segment takes a strong edge to the
  owner's term domain at its first read (`DomainPin`) and then reads without
  a `Weak` upgrade or payload re-check. This gives the same guarantee as the
  lease comparison the decision names, without threading the lease through
  `ProcessTermScope` construction. The scope signature is unchanged.
- **Qualification is lazy.** A scope that never reads its owner never
  qualifies it. A run of mutations through the guard qualifies once, at the
  next read. An append publishes its new descriptor into the cached geometry.
- **No `test_heap` reservation.** Fitting construction checks capacity per
  cell under the segment. A reservation would add state the interpreter
  carries across instructions for no measured gain, because the per-cell
  check is a compare against the cached young capacity.
- **Child exact-start** is a debug assertion, as decided. A holder word is
  qualified when it enters a construction as well as when it is read.
- **Obligations word.** The gated fields are private to `DispatchGates`. Three
  conditions the gates do not own (a native return trace, a trace-pattern
  compile holder, native call state) raise their bit through a `note_*` call
  beside the few sites that publish them. Debug builds assert at every fast
  instruction that a clear word means no condition holds.
  `force_all_slow` (or `DREAM_FORCE_ALL_SLOW_DISPATCH`) sends every
  instruction down the full path in test-observability builds. The
  resident body now owns an inline `ResidentSlotRequests` cell. The
  per-instruction callback path is removed while the action check remains at
  the original completed-instruction boundary. GC/system one-shots and the
  retained inbox-prefix service level have separate cells; slot entry clears
  only the one-shots and refreshes the level from `RequiredInboxPrefix`.
- **Typed process term lender.** `ProcessTermContext` stores a typed reborrow of
  the exact `ProcessTermScope` in `Cell<Option<ProcessTermScope>>`. The reborrow
  shares the parent's segment and policy. A private guard restores it on return
  or unwind. Higher-ranked readers still prevent
  views from escaping, and the single-implementor
  `CurrentProcessHeapBackend` trait is deleted.
- **Call classification.** Direct lowered external calls already carry
  immutable BIF and process-BIF indices, and activated modules classify plain
  user sites. Dynamic `apply` targets remain runtime values, so this cut adds
  no call-site table. Argument-dependent BIF reduction costs continue through
  the dynamic-cost callback and its typed panic-fault boundary.
- **Accounting.** The microstate phase fast path is inline, a move to the
  phase already held publishes nothing, and a home scope holds one `Arc`
  where it held two. A scheduler pass reads the clock for resident services
  only when one is waiting. The trace-retirement check already tested a
  pending count before taking the registry lock. The cold-product-entry
  saturation bit is not done: it sits in the native code service, behind a
  JIT feature, and needs S4's agreement.

Measured against the structural baseline (instructions:u, same workloads,
interleaved, frame-pointer builds): ring -9.0%, gen_server -6.1%, ETF -3.9%, parse
-1.7%, boot -2.0%, counters unchanged. The projection in this decision (ring about 3.1x,
gen_server about 3.5x) assumed the send, ingress and install paths read
through the segment too. They call term functions that open the owner
afresh, and a ring hop still opens storage 45 times, down from about 60. An
opening costs 0.6 percent of the instructions in total, so converting the
remaining opens would gain about half a percent. What is left of the read
bucket is the interpreter's per-read glue, the external pid records the send
path reads, and per-BIF context setup. The custody and copy costs that
dominate gen_server belong to S1 and S3. The fitting cons law is met: 1.0
opening per cell (was 3.0), 0 construction requests, 0.004 slow prologues per
instruction.

## Consequences

- Reads and fitting construction through the segment cost what ADR 0041 and
  the operation-cost boundary specify. The send, ingress and install paths
  reach it as their term functions take the segment's geometry (ADR 0061).
- A missing-root bug is still caught when the stale holder is read. A
  corrupted heap interior that passes the range test yields a wrong value
  rather than a rejection in release builds. It cannot cause an
  out-of-bounds read.
- `ProcessHeap` regroups its policy fields without changing its size.
- The `take_instruction_action` callback and table entry are deleted. The
  interpreter reads the body-owned request cell through `ResidentOps` without
  changing the original instruction, reduction or signal-fetch boundary.
- `CurrentProcessHeapBackend` and its backend module are deleted; native,
  interpreter and fitting-send consumers use the same typed term scope loan.
- No new unsafe, crate, layer edge or BEAM-visible behavior change.
