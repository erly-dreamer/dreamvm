# 0062: Run native code in the slot, on a process-owned stack, through link cells and helpers

Status: Proposed
Date: 2026-10-18

Supersedes: ADR 0053 (execution-word integer native product) and ADR 0054
(scoped term-control native product). ADRs 0055, 0056, and 0057 remain
rejection records.

Amends: ADR 0050 (link cells as binding consumers, borrowed in-slot bindings,
slot-barrier retirement, lease borrowing). Clarifies: ADR 0048 (a native stack
segment is the authority for its extent), ADR 0051 (the deleted fast resume
re-expressed through the lease) and ADR 0009 (separate qualification for any
new helper bridge).

Relates to: ADR 0033 (fiber thread pin), ADR 0036 (BIF capability axis),
ADR 0041 (execution words), ADR 0045 (Rust and BEAM share one process),
ADR 0049 (B5), ADRs 0059 to 0061 (S1 to S3), and the
[S4 design](../design/s4-native-frames-and-links.md).

## Context

The native boundary was 55 percent of the basket's mean instruction gap in the
2026-10-18 attribution. Four mechanisms carried that historical gap:

- Every native suspension publishes every native parent as an interpreter
  frame and every resume re-collects and re-verifies them, because the
  collector, introspection and purge walk only interpreter frames: 18.6
  records per Fib yield, about 24k instructions.
- Every budget yield and every native-to-interpreter handoff is a full
  scheduler slot round trip, about 11k instructions; a native-loop call to an
  interpreted callee takes 2.15 slots.
- ADR 0053 forbids imports and helper relocations, so every `call_ext` and
  every binary match exits to a Rust host loop that emulates the callee as a
  projection, re-derives the call's entry debit from bytecode and BIF tables,
  and re-enters. The callee never runs native code.
- Coverage stops at integers: compound values, BIFs and matches cannot run in
  generated code at all.

ADRs 0054 to 0057 tried shape-specific products. 0055 regressed its row, 0056
was rejected under a since-removed threshold, and 0057 was rejected and its
product deleted. Each kept the expensive boundary for every shape it did not
name.

The current integer product now runs Direct entry in the dispatcher's slot,
refills a quiet budget in that slot, and retains one typed bank across real
yields and moving GC. It still publishes the full bank at an unprojected
external call, verifies active parents at each machine entry and after host
projections, and searches source sites and derives entry cost in that host
loop. The historical yield and slot costs no longer describe the accepted
current cut; the remaining external boundary must be measured against it.

The historical default avoided these costs with a raw scheduler pointer for
fast resume, per-scheduler dispatch tables and a rule that native code never
held frames across a collection. The C1 and C3 cuts deleted those owners, and
its reductions were not OTP's. Nothing ships until the structural program
completes, so the replacement is a direct cutover.

## Decision

### Scoped transaction implementation amendment

The ABI 3.5 correctness checkpoint targets the local gen_server request transaction
specified in the [S4 scoped transaction contract](../design/s4-native-frames-and-links.md#scoped-transaction-implementation).
It includes the real client, server loop, callback, reply and timeout owners.
This amends the broader proposal's exit-only send, receive, fun and handler
exclusions for that consumer. A new native stack or machine-link implementation
is not a prerequisite: arbitrary terms and frames remain canonical, useful
Small/control work is generated, and typed helpers invoke original primitives.

The implementation candidate uses `ScopedTransactionAbi35`, ABI 3.5,
discriminant 11 and roles 24 to 26, behind the backend's direct default-off
`scoped-transaction-jit` feature. It does not reinterpret ABI 3.0, revive a
rejected identity or supersede the current integer product. The detailed
source-plan, layout, helper and fresh-entry contracts live in S4. Invocation
requires the complete new emitted-call and scoped helper qualification;
this amendment grants no foundation unsafe exception.

End an invocation before an interpreted child. A one-shot hint in its real
return frame can offer fresh qualification only after complete canonical
return processing. It carries no old native invocation or ownership. Keep
actual integer banks, executable retirement owners and ABI 3.0 attachments
until their complete supported consumers are replaced. Measure both useful
entries and refused/unrelated-return overhead before acceptance. The broader
ABI 4.0 stack/link proposal remains unselected.

### Canonical-state native execution amendment

The scoped ABI 3.5 implementation is an unpromoted correctness checkpoint.
Matched ordinary releases show substantial native configuration losses on
both the original request and ring workloads. Repeated per-frontier source,
shape, instruction and settlement work, plus fresh call entry, remains visible
in paired profiles. Those profiles do not attribute the entire loss or prove
ordinary recovery.

The next substantial consumer is the
[canonical-state native run](../design/s4-native-frames-and-links.md#canonical-state-native-run).
Select `CanonicalRunAbi36`, persistent discriminant 12 and exact ABI 3.6,
under a direct default-off `canonical-run-jit` backend feature. It has its own
helper graph, schema, signatures, lowering and physical commitments. Exact
binding and invocation reject old or differently versioned providers even if
sizes match. ABI 4/tag 9 and the broader NativeStack/cell proposal remain
unselected; the candidate grants no new foundation unsafe exception.

Use one take-once Dispatcher capability, narrow semantic helpers and canonical
X/Y and real return/catch frames. Commit a linked call's canonical frame and
module before child machine entry. Escape unwinds machine frames without
recommitting or popping those canonical frames. Bound machine depth, keep
tails from growing the host stack through the S4 `TailReady` target trampoline,
and collect only after machine frames and loans end. Cross-function tails
inherit the existing waiting caller; generated child-call loops and the root
driver reenter the committed target without repeating preparation or debit. Preserve exact original preflight, paid phase and successful
postlude. No second scheduler, frame stack, root owner or binding directory
is selected.

The S4 contract owns the complete producer/consumer, safety and deletion fence.
The real linked child with parent Y, forced Minor and slot end is an early
feasibility control within that batch. Complete original request/ring behavior
and performance against ordinary default decides selection, not improvement
over ABI 3.5. Delete the replaced one-op bridge only after that full consumer
is established; keep still-supported integer and ABI 3.0 boundaries. The
broader proposal below remains conditional on a concrete consumer, not this
implementation's default design.

### First complete producer and consumer boundary

The following current-ABI integer boundaries and later ABI 4.0 proposal are
separate conditional designs, not prerequisites for ABI 3.6.

Before selecting a new artifact ABI, retain the current product's native
caller across a non-tail `CallExt` and its ordinary interpreter dispatch. The
existing `NativeExternalCallerAttachment` moves the sealed typed bank and
active state into `pending_external` and then the committed return frame. The
process roots its active, pending and frame-attached banks by each original
site's live roles. The interpreter receives only the call argument X prefix;
the caller's Y and parent words remain in the attachment. A nested native
callee gets a fresh active bank. Normal return puts X0 into the original bank
and resumes its original Task control without recollecting parents. The
current `CallExtOnly` path publishes its bank and drops its pending attachment
because it installs no return frame. Retaining a tail caller requires a real
marker and all of its root, return, observer and unwind consumers in a later
cut; this first cut leaves that path's publication intact.

The Task's existing move-only continuation remains the sole owner of the
`CodeBindingLease` and original reconstruction packet. The existing return
attachment and `parked_native_callers` remain live for this boundary. Frame
observation and exception unwind materialize crossed native extents through
that Task control before canonical walkers read them; purge inspects the
attached return frame and the same control. GC visits every retained live
bank even when the interpreter or another native callee is above it. Capacity
is preadmitted, dead X and inactive Y are normalized before attachment, catch
and stack-size accounting include interleaved extents, and refusal before
dispatch restores the original bank. A post-effect failure cannot resume
bytecode against stale canonical frames. This current-ABI cut removes full
parent publication on the non-tail external user-module handoff. It grants no
link target, helper call or new unsafe bridge. The design's section 2.1.1 closes
its full producer, consumer and differential test boundary.

### First actual machine-link proof boundary

The next candidate is one real non-tail external user-module `CallExt` into
a published integer callee packet without external calls, with one outstanding
cross-binding machine call. Local child recursion and an opaque retained
argument must survive an actual slot end. It reuses the current typed banks,
external-caller attachment, move-only Task continuation and parked callers;
a packed native stack is not a prerequisite. Section 2.1.2 of the S4 design
specifies its bounded producer, consumer and evidence gate. The ready driver
runs after native exit and is not evidence of a machine link.

Before child entry, preadmit every bank, attachment, ordinary return frame,
materialization reserve and Task control seat. Generated code spills caller
successor roles, pays the original target debit once, polls at the qualified
source and makes an actual indirect call through one guarded immutable
target. Synchronous return uses the real child X0 without a native exit.
Child escape first unwinds every machine frame, then commits the
already-started call before GC, observation, resident release or bytecode.
This commit transfers the exact already-owned child request and binding,
parks the caller and installs the actual stopped child state and ordinary
cross-module return frame. It cannot use
`commit_ready_native_external_call`, whose qualification and debit would
replay the boundary. Invalid entered state must materialize or terminate,
never replay.

For this first bounded candidate, prepare the exact callable request and
native binding eagerly while the service is Open. The request owns its
`CallableGenerationLease` through `ExecutionModuleDispatchBorrow`; the
binding owns text and packet. Both remain invocation-local under the
parent's qualified run. No deferred Closing pin or joined close barrier is
needed. Unentered owners drop after the machine loan and before CPC,
quiet refill or resident release. On escape the same owners transfer
without weak upgrade, resolution or new permission. The broader proposed
borrow-and-pin design below does not govern this eager first boundary.
ADR 0053 specifies its private ABI 2.1 experiment; this ADR remains Proposed.

Closed-local-body entry safety and external-symbol checks do not qualify
foreign indirect targets. Producer and independent completed-product consumer
must inspect all calls, including unreachable blocks, prove context-cell
provenance, same-target entry/code/view, guards, exact signature and child
frame, spills, debit, continuation and child-escape publication, and reject
unrelated indirect, tail and exception calls. Seal the exact object/product;
mutation tests must reject changed operands, offsets, signatures, guards and
stores. This is a new scoped machine-entry proof, not an unsafe grant from
ADR 0062, ADR 0054 or a lifetime tournament. No helper callback, unused helper
slot or new exit kind is required for this first capability slice.

Real fixtures must cover moving GC over caller and recursive child roots,
forced actual slot end, fresh resume, observer/unwind, trace, reload, purge
and close-borrow-pin races against the interpreter and pinned OTP 29.0.5.
Test evidence must witness the emitted indirect call and zero native exits on
synchronous success. Measure against today's arithmetic projection, which may
win. Delete only replaced ready/projection sites; retain ordinary `CallOut`.
This does not close full L3 or S4, select the broader ABI, or claim a gain.

### One product

For the broader proposal, select `ExecutionWordNativeAbi40`, artifact
discriminant 9, ABI 4.0, for
little-endian x86-64 Linux with System V. It replaces the integer product and
deletes discriminants 1, 2, 3 and 8 and their features. The entry signature
stays `entry(runtime*, code*, frame*) -> u32`. Exits are Return, Yield,
Interrupt, Deopt, Refused, CallOut, LinkedCall, Raise and Incident.

The runtime context carries the code epoch word, the helper table and a
take-once reference to the slot's run scope. The code context carries the
binding view's link cells and site table. The frame context carries the
process X bank and the native stack segment.

The later product must prove that indirect call targets come only from a
code-context link target or runtime-context helper slot. The current loader
validates relocations, while its completed-CLIF consumer validates a closed
local import graph; neither presently proves indirect pointer provenance.
The new producer verifier and independent artifact consumer must close that
gap before admission. Undefined symbols and foreign relocations stay refused.
This replaces ADR 0053's "no external imports or helper relocations": text
still carries no runtime address, so JIT and AOT objects stay VM-neutral.

### Native execution happens inside the dispatcher's slot

Generated code is entered only by the dispatcher: at a nominated local call,
at the resume of a process whose top frame is native, and on return into a
native run. The activation borrows the dispatcher's `RunLease`, its S2 storage
segment and the process for the duration of the call. It does not consume a
lease per entry. The out-of-slot drive, its continuation and the parked
external-caller attachments are deleted only after the final product consumes
their return, observer, unwind and cancellation duties.

### Native frames are a process-owned stack segment

Native frames are records `[header, Y0 .. Yn-1]` in a process-owned
`NativeStack`, in stack order. The header is an immediate word holding the
return coordinate and `n`. Every Y slot is initialized at `allocate`. Runs of
native records are referenced from the interpreter stack by a `NativeRun`
return frame. Scalar positions in the process segment join each run and
cross-binding call to the Task's move-only control. That control owns borrowed
binding-view ids while the slot continues and exact `CodeBindingLease`s after
it ends. The interpreter never owns or duplicates the native service's
private lease.

The collector walks the segment as roots. Every other frame observer
materializes the segment into interpreter frames through the verified
publication path first, then walks as before. These observers are frame
`process_info` items, the purge scan, the debugger, exception unwinding that
reaches a run, and a re-entry refused by admission. Deopt converts only the
top record. The segment holds no machine address, register or borrow, so no
machine frame crosses an exit from generated code.

For ADR 0048: within its extent, the segment is the authority, not a shadow of
interpreter frames. Materialization transfers that authority one way, and
there is no period in which both describe the same extent.

### Quiet budget expiry continues in the slot

At budget expiry, the dispatcher and generated code ask the slot whether the
scheduler has anything else to do. The slot answers from actual scheduler-local
pending owners and one per-home `AtomicBool` doorbell. Every cross-thread
producer rings after publication, and the ordinary slot head takes the bell
before its ordered drains.
When nothing is pending, the slot performs the switch accounting a real switch
performs and refills the budget. That accounting covers reductions, the
context switch, the slot clock, the one-shots and `long_schedule`, and it is
one function shared with the real path.

The slot never continues when another resident or host service is runnable,
a timer is due on the installed clock, a slot-boundary collection is due, or
the process has schedule tracing, profiling or monitoring active. It also
never continues while msacc is enabled.

For ADR 0051: this re-expresses the fast resume deleted with the old
scheduler, without a raw pointer. The lease already holds the store
exclusively, and the doorbell is an ordinary shared atomic.

### Link cells

Each external call site in a binding view owns a link cell. A cell holds an
immutable target recording the epoch it was bound under, its kind (native
callee, helper-callable BIF, or call-out), the entry debit, and the callee's
entry and code context.

Generated code compares the target's epoch with the epoch the activation
observed, which it refreshes when a poll sees the code epoch move. This is
OTP's cached active code index. A miss resolves through the interpreter's own
dispatch and debit rules, and binds only an admissible current export with a
published view or a helper-callable BIF. Undefined functions, `on_load`,
traced callees, NIFs and unadmitted callees call out to ordinary dispatch in
the same slot.

For ADR 0050, cells are binding consumers, and in-slot activations borrow
binding views without a per-call lease. Retirement follows OTP's code barrier:

1. Publish close or rebind and ring affected homes. Retain Closing views
   and replaced immutable targets until readers quiesce, even on repeated
   rebind while a view stays Open.
2. Unwind machine frames, end bank/read borrows, pin surviving entered
   extents into Task controls, then acknowledge the scheduler generation.
   Quiet logical refill does not acknowledge quiescence.
3. Retire after reader acknowledgements and lease release. Idle homes must
   have no old readers; offline homes drain or transfer them. New homes join
   after the published generation. Shutdown drains or discards entered
   extents before service teardown.

Targets contain borrowed ids/addresses, not strong callable or callee-view
leases that create idle pins or cycles. Bound and account retired-target
capacity; exhaustion refuses binding. Entry holds a live service capability
through pin/acknowledgement, not just a weak reference or an upgrade dropped
before machine entry. The joined callable/native barrier above permits only
already-entered witness conversion while Closing. Purge scans these exact
extents; hard purge kills the process before its pins drop.

Admission refuses native execution, and a refused resume materializes, while
any of these is active:

- meta trace patterns;
- a call-count, call-time or call-memory session;
- the process's `TRACE_CALLS` flag;
- `save_calls`;
- the debugger.

### Runtime helpers

One fixed, append-only helper table serves stateless and env BIFs, GC BIFs,
`test_heap`, cons and tuple construction, binary matching, segment growth, and
read-only term and map access. It also serves the budget, revalidation and
link-miss operations.

BIF helper classes require an explicit audited table-build decision. The
current `BifEntryView` does not carry such a class, and a false
`bif_may_trap` result does not prove a pure operation. A BIF that may trap or
yield, needs a process effect, is a Rustler NIF, or reenters BEAM is exit-only.
A bounded inline prefix is helper-callable only when it can refuse before
mutation. The current `counters:add/3` projection is a once-only resource
effect, so it requires a separate prepared-result and no-replay proof or
remains a callout.

Helpers call the interpreter's implementation of each operation, including its
reduction charge. They read and construct only through the slot's S2 segment,
reach the owner mutably only through its mutation guard, never retain a view,
and never enter a future, trap, resource or exit record. Generated code never
dereferences a term word. A helper panic is contained and exits as an
incident. `BifRef` indices name BIFs in text, and the executing VM's table
answers capability presence.

### Per-site facts

Source-only facts are constants sealed into the reconstruction packet: debits,
`BifRef`, helper class, match commands, offsets and live counts.
Resolution-dependent facts live in the link target under its epoch. Nothing is
re-derived per call.

### Coverage

Admitted bodies may hold any execution word in X and Y, use Y frames of their
`allocate` size, call external functions through cells inside any admitted
body including recursion SCCs, and use the helper operations above. Funs,
`apply`, receive, send, map construction, try and catch, and non-SCC local
calls stay interpreted until a measured consumer selects them.

### Unsafe

The existing audited entry transmute does not itself authorize a helper
bridge. The proposed bridge would reconstruct a take-once run scope while
generated code can write the typed bank, then let a helper read or collect.
Before acceptance its design must prove that all mutable machine bank loans
end before the helper borrows the heap, every live X/Y word is a writable root,
and raw input pointers are refreshed after relocation. ADR 0054's separate
term-callout evidence does not transfer to this bank layout. Any new unsafe
stays in a specifically audited, feature-gated JIT bridge under ADR 0009 with
its own Miri, fault, loader and matched-performance evidence. Machine
execution remains outside Miri and needs the independent indirect-target
consumer and differential proof.

### Evidence and acceptance

Exact laws on real fixtures:

- zero native records published per quiet yield;
- zero slot round trips per quiet expiry;
- zero native exits per linked external call;
- zero slot transitions per native call to an interpreted callee;
- zero records re-collected per resume;
- zero per-site derivations per call;
- reductions, yields and `context_switches` equal to pinned OTP, and equal
  between in-slot continuation and a forced slot end.

The permanent test configurations are evidence, not products, and stay in test
builds:

- forced slot end;
- forced materialization;
- forced cell miss;
- collection at every helper;
- fact recheck.

Fairness laws give a BEAM sibling, a fiber, an Async Rust host, a timer under
the real and virtual clocks, and a remote arrival progress within one budget
of a native loop. Each doorbell producer has its own law.

Purge, reload, trace, `save_calls`, `error_handler`, `max_heap_size`,
hibernate and exception-depth fixtures pass the pinned-OTP differential. The
interop stage checks pass, including the ejected AOT link probe on ABI 4.0.
The external calls, identity append, Fib, counters and parser rows are
re-measured against the design's projections.

### Deleted at the series tip

- the out-of-slot native drive and settlement;
- `pending_native_execution`, parked native callers and
  `ReturnFrame::native_caller`;
- per-resume re-collection and verification;
- host-loop emulation;
- the per-call entry-cost derivation;
- the per-call cold-entry and trace-lock probes;
- `ExecutionWordIntegerMachineChildAbi21`, `ScopedTermControlAbi30`, and
  `LegacyOwningAbi12`;
- the `scoped-term-control-jit`, `nested-native-callers-consumer`, and
  `unsafe-jit` features;
- helper catalog v1.

The design's section 7 lists files and sizes.

## Consequences

- Native code costs what its operations cost. An exit to the interpreter
  happens on refusal, a real switch, or an operation the product does not
  admit. Projected work-only ratios after S4:
  - external calls 0.35 to 1.05;
  - identity append 1.3 to 1.8;
  - Fib 1.08 to 1.10 in instructions, about 1.0 in cycles;
  - counters 0.23 to 0.47;
  - parser about 2.0, with the rest owned by S5.
- Frame observers pay O(depth) once per observation instead of every yield
  paying it. A process observed often by `process_info` frame items runs its
  materialized frames interpreted until they return.
- The doorbell remains the slot head's external-work indication. A producer
  that fails to ring can hide its work, so the existing wake tests guard it.
- Code retirement waits up to one reduction budget per busy scheduler, as
  OTP's code barrier does.
- S5's preserving collector walks native records through the same root
  inventory.
- New native operations are helper-table entries, not new products.

## Alternatives rejected

- **A native frame kind that every walker decodes.** It duplicates
  OTP-format stack logic in six walkers, for observers that occur zero times
  per op on every measured row.
- **Publishing at every real slot end.** It keeps O(depth) work per real
  switch, per deopt and per call to an interpreted callee.
- **Stack maps over machine frames.** A machine frame cannot own a parked or
  migrated process.
- **A lease per linked call.** It puts a contended atomic on every call. The
  slot barrier gives the same guarantee for in-slot borrows.
- **Per-scheduler dispatch tables or a raw scheduler pointer.** These are the
  lifetime authorities ADR 0050 and the C3 cut deleted.
- **More shape-specific products.** ADRs 0055 to 0057 measured them.
- **Inline heap reads in generated code.** They would put segment geometry in
  the ABI and add unsafe reads outside ADR 0049's audited module. That is
  reversible layout policy, open to a later tournament under ADR 0051.
