# S4: native frames are real frames, and native code links natively

Status: Selected (outline; the full design and its ADR follow). Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md).
Date: 2026-10-18. Builds on the [S1](s1-run-lease-custody-proof.md) and
[S2](s2-slot-scoped-storage-access.md) designs.

## Outcome

Generated code keeps running across a budget yield when nothing else on the
scheduler can run, keeps its native parents as native frames until a real
slot end, calls native callees directly through epoch-validated link cells,
and reaches BIFs, binary matching and allocation through a per-VM helper
table. An exit to the Rust host happens on refusal, not on every external
call or match.

Targets (2026-10-18 attribution, instructions:u per op): Fib per call 73.7 to
about 49 (historical 45.3); external calls 1,108 to about 180 (173); identity
append 2,964 to about 150 (100); counters 3,936 to under 600 (1,087); parser
880.6M to under 480M per pass (239.8M; S5 removes most of the rest).

## What it removes

| Mechanism | Today | Under S4 |
| --- | --- | --- |
| M6 slot round trip per yield | Every budget yield and every native-to-interpreter handoff ends the slot: lease release, `run_one_slot`, re-lease, lexical re-entry, module snapshot, housekeeping. About 11k instructions per yield; a native-loop call to an unprojected callee takes 2.15 slots. | In-slot continuation (part A). A handoff to the interpreter for an unprojected callee runs in the same slot. |
| M7 native parent publication | Each suspension publishes every native parent as an interpreter return frame (`NativeLocalCallLoan::publish_before_instruction`, `crates/dreamvm-interp/src/selected_native_entry.rs:3004-3124`); each resume re-collects, re-encodes and re-verifies them (`execution_word_invocation.rs:855-888`). 18.6 frames per Fib yield. | Native frame records stay native while the slot continues (part B); publication only at a real slot end, reentry or observer demand. |
| M8 native host loop | Every `call_ext` and `bs_match` exits to `execution_word_invocation::execute` (`:909-1060`), which verifies parents, searches calls linearly, decodes the bank, emulates the callee as a Rust projection and re-enters. | Link cells and the helper table (part C). |
| M8a per-call facts | Entry debit and BIF class re-derived per call (largely fixed by tunables). | Baked per site at text preparation, guarded by the epoch (part D). |

## Part A: in-slot continuation

At budget expiry the dispatcher or generated code asks the slot whether the
scheduler has anything else to run. If not, it counts the context switch,
refills the budget and continues under the held lease. This is the deleted
fast resume re-expressed without a raw scheduler pointer: the lease already
holds the owner exclusively (S1), so the question is local state plus one load
of a scheduler-level pending-work word.

The quiet predicate is false when any of these holds: a runnable resident in
the local run queue; nominated host owner-service work; a republished fiber
trap; a staged cross-owner arrival, signal, kill or remote request for any
resident of this scheduler; a due timer, read through the installed clock so
virtual time is honored; I/O readiness or a dirty or offloaded completion
awaiting delivery; a system task or GC request; a pending trace, debugger or
code-change obligation (the S2 obligations word). Every cross-thread producer
bumps the pending-work word; local producers set their own bits. OTP's
`schedule()` performs the same timer and I/O checks at the same moment, so
reductions and `context_switches` stay exact.

## Part B: walkable native frames inside a slot

The statepoint parent records that publication already builds become the
frame records of a running native activation. While the slot continues they
live in the activation's running bank, chained so that GC (a collecting
helper), the owner's own introspection answer, and exception reconstruction
can walk them through their descriptors. They are never retained across a
slot end: a real switch, suspension, general reentry or fiber park publishes
exactly as today and unwinds the machine frames.

This keeps the process contract's rule that no machine frame, register
address or heap borrow crosses a handoff, and ADR 0045's one parent schema:
Rust parents and generated parents share it. An observer that needs
interpreter frames (purge, backtrace for another process, trace takeover,
debugger) arrives as a signal or obligation, which makes the quiet predicate
false and ends the slot through ordinary publication.

## Part C: link cells and the helper table

- **Link cells.** Each native call site gets one cell holding the callee's
  native entry and the code epoch it was bound under. Generated code loads
  the cell, compares the epoch, and calls directly; a miss calls the host,
  which resolves through ordinary dispatch and may rebind. This is OTP's
  export-entry model. Cells live in VM-local native text (ADR 0050), so the
  delivery plan's ban on per-scheduler text authority holds. The obligation is
  "a cell never outlives its generation", which the epoch provides; the
  interpreter call-site cache already uses the same rule.
- **Helper table.** One table per VM, reached through the runtime context
  pointer the entry already receives, so text carries no VM addresses and AOT
  objects link without relocations into the runtime. Entries: stateless and
  env BIF calls by `BifRef`, binary-match commands, allocation with
  `test_heap` semantics under the S2 segment, and the S3 effect interface for
  fitting sends. Process BIFs with effects, `wants_process` callbacks,
  Rustler NIFs, and anything that may reenter BEAM are exit-only.
- **Invalidation.** Code load, purge, trace-pattern changes and `save_calls`
  bump the epoch the cells and per-site facts compare. Per-process call
  tracing is tested in the callee prologue through the obligations word.

## Part D: per-site facts

The entry debit, BIF class, dispatch class, successor and fail offsets, and
match command shape are computed once at native text preparation against the
executing VM's BIF table and baked as constants guarded by the epoch load.
The reconstruction packet (ADR 0053) already binds exact source sites, so
these facts are as authoritative as facts re-derived at run time.

## Invariants

| # | Invariant | Holds today? |
| --- | --- | --- |
| N1 | One slot runs at a time per scheduler thread, under one exclusive lease. | Yes (S1 I1) |
| N2 | A native activation's machine frames never outlive its slot. | Yes today, by publication at every yield; S4 keeps it by publishing at every real slot end. |
| N3 | Every live root of a native frame is in descriptor-described slots at every collecting helper. | Yes for the current single-frame product (ADR 0053 verifiers); S4 extends it to the frame chain. |
| N4 | A link cell's target belongs to the generation named by its epoch. | Needs the epoch bump on load, purge, trace and `save_calls` changes. |
| N5 | Helper calls run under the S2 segment and never enter a future, trap, resource or exit record. | Needs S2. |
| N6 | Capability presence is decided per VM. | Yes (ADR 0036); S4 resolves against the executing VM's table. |

## ADRs

A new native product ADR: amends ADR 0053 (helper table and link cells, a new
ABI version, the "no external imports or helper relocations" sentence
replaced by "one audited helper table reached through the context"); amends
ADR 0050 (link cells as binding consumers); clarifies ADR 0048 (in-slot native
frame records are the authority for their extent, not a shadow of interpreter
frames) and ADR 0051 (the deleted fast resume re-expressed through the lease).
Supersedes ADR 0054 and ADR 0057 and deletes their default-off products: one
general product with helpers replaces the shape-specific sequence, which
ADRs 0055 to 0057 showed keeps the expensive boundary everywhere else. Updates
the [native statepoint design](native/native-statepoint-kernel.md) and the
[native execution contract](native/native-execution-contract.md). No new
`unsafe` exception: the entry, cells and table stay inside the existing audited
loader and invocation boundary.

## Interop

See the [interop compatibility analysis](structural-change-interop-compatibility.md),
section S4. In short: native hosts, fibers and ports are protected by the
quiet predicate; no generated code runs on a fiber stack; `dreamvm:spawn_native`
and Rustler NIFs are exit-only helpers; `rust/2` doubles and
`dream_extensions` keep per-VM presence through per-VM resolution; the
ejected AOT link probe covers the new ABI.

## Risk

High. The frame-chain root walk is the new safety surface (N3); a missed root
is a use-after-move. The in-slot predicate is a fairness surface: an
incomplete predicate starves other homes without failing any output test, so
the predicate gets its own latency laws (a sibling process, a fiber, a Rust
host and a timer each make progress while a native loop runs). Link-cell
invalidation must cover trace, reload and purge exactly. Mitigations: Miri and
property tests over the frame chain with forced collection at every helper;
the sieve and sibling-latency controls; a test configuration that forces every
cell to miss and every yield to end the slot, run as a differential.

## Expected gain

The largest of the program on five rows: external calls 4.05 to about 1.05,
append 6.98 to about 1.53, Fib 1.51 to about 1.09, counters to about 0.47,
parser 3.10 to about 2.00 (instruction ratios after the tunables and S1 to S3).
Messaging rows move little: their slot ends are real switches.
