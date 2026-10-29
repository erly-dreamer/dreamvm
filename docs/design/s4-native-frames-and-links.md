# S4: native frames are real frames, and native code links natively

Status: design for [ADR 0062](../decisions/0062-native-stack-links-and-helpers.md)
(Proposed). Date: 2026-10-18. Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md). Builds on
the [S1](s1-run-lease-custody-proof.md), [S2](s2-slot-scoped-storage-access.md)
and [S3](s3-effects-commit-in-place.md) designs and ADRs 0059 to 0061.

## Outcome

The next implementation candidate is the
[canonical-state native run](#canonical-state-native-run). The
[scoped transaction](#scoped-transaction-implementation) is an unpromoted
correctness checkpoint. The NativeStack, link cells and ABI 4.0 design below
remain conditional, not prerequisites or selected physical authorities.

In the broader ABI 4.0 target, generated code runs inside the dispatcher's
slot, under the dispatcher's lease
and storage segment. Its frames live in a process-owned native stack segment
that the collector walks and that survives a real slot end as ordinary process
data. Interpreter observers that need frames (backtraces, purge scans,
exception unwinding) materialize the segment into interpreter frames on demand;
nothing else ever does. A budget expiry with nothing else runnable refills the
budget in place, with exactly the accounting a real switch would perform. A
`call_ext` loads a per-site link cell, compares the code epoch it was bound
under, and calls the callee's native entry directly. BIF calls, binary
matching, construction and term reads go through one fixed helper table
reached through the runtime context. Generated code leaves the slot only for a
real switch, and leaves generated code only on refusal.

Exact counter laws (all on real `.beam` fixtures, test-observability builds):

| Law | Current accepted cut | Full S4 target |
| --- | ---: | ---: |
| L1 native parent records published per quiet yield (Fib 32) | 0 | 0 |
| L2 scheduler slot round trips per quiet budget yield | 0 | 0 |
| L3 native exits per linked `call_ext` (native or BIF callee) | 0 for an admitted closed integer child; host consumers remain outside that boundary | 0 |
| L4 scheduler slot transitions per native call to an interpreted callee | Re-measure after in-slot Direct cut; 2.15 was pre-cut | 0 |
| L5 parent records re-collected or re-verified per resume | 0 re-collected; active parents still packet-verified | 0 |
| L6 per-site fact derivations per call (`function_at_ip`, `saved_call_dispatch`) | Cold only; warm activated-site fact reuse | 0 |
| L7 materializations per real switch of a native process | 0 | 0 |
| L8 reductions, yields and `context_switches` against pinned OTP | equal | equal |
| L9 reductions and `context_switches`, in-slot against forced slot end | equal | equal |

Same-loan quiet budget refills reuse the preceding machine exit's parent
coordinate verification. Their entry keeps constant-time extent checks;
first entry and physical resume still verify the bank. Every machine exit,
freeze, materialization and observer retains its existing validation.

An empty sealed parent directory selects zero runtime parent capacity: its
complete emitted local call-return inventory proves that the activation
cannot push a parent row. Other packets retain the configured bounded
capacity. The static packet maximum and fingerprint are unchanged. Current
X/Y storage, external caller attachments and their control owners remain;
only the unused parent vector allocation and initialization disappear.

L5 therefore remains open for the other O(depth) `verify_parent_records` calls,
including checks after projected host operations. `ScalarCalls` still searches
its site list and selects external entry cost for projected calls. The
current reader caches immutable function and target dispatch facts in the
original activated module's `site_fact`; warm calls reuse those facts while
retaining source qualification and current save-calls debit selection. The
mixed external-caller cut removes publication and re-collection at the real
non-tail `CallExt` handoff; it does not claim L3 or all of L5. L6's remaining
cold derivation is distinct from repeated warm debit selection.

Targets (instructions:u per op, work only, after the tunables and S1 to S3):
external calls about 700 to under 173 (historical 173), identity append about
700 to about 150 (100), Fib 68 to about 49 (45.3), counters about 1,100 to under
500 (1,087), parser about 744M to about 485M per pass (239.8M; S5 removes most
of the rest). Section 10 derives them.

## Current-ABI production boundary

The selected bounded integer product is ABI 2.1, discriminant 10, under the
existing `execution-word-jit` default. One qualified already-loaded user-module
CallExt source can call one closed integer child without the host dispatch
loop. Retired integer ABI 2.0 and its temporary selector are removed. The
completed-CLIF and sealed-object proofs remain required. Scoped term-control
ABI 3.0 keeps its separate contract. The prepared-effect product in ADR 0057
was rejected and deleted.

The capability accepts a measured cross-module gain alongside control costs
and uncertainty. Its source selection does not qualify the final ordinary
default composition or establish neutral overhead, noninferiority, full S4,
ABI 4.0 or original-basket recovery. Dated performance evidence owns the exact
products, phases and numerical observations.
L3 is met only inside this admitted closed-child boundary. Cold/refused
admission, multiple-source callers, children with external calls and binary/BIF
projections retain their original host consumers. The broader L3 target and
ADR 0062 remain open.

The current-ABI consumer keeps the execution-word integer artifact. A Direct
cold call, return and retained resume
enter through the dispatcher's original slot, current BIF context and
`NativeLocalCallLoan`. The same mutable loan remains live across a quiet
budget refill; its immutable reader ends before polling and raw input pointers
are reconstructed before each machine entry. No term view or machine pointer
escapes that lexical loan.

The process owns the Direct X/Y bank and typed parent records across physical
budget yields under the original code lease. A refused quiet poll freezes the
sealed live roles; collection rewrites only those roles and active parent Y0
words. Excluded current X/Y cells become nil/NonValue before freezing, so later
materialization never revalidates stale dead words. Ordinary opcode, external,
deoptimization, exception and frame-observer boundaries materialize through the
existing interpreter publisher. This cut does not introduce `NativeStack`,
link cells, helper calls or ABI 4.0, and it does not claim their counter laws.

The first doorbell is one `AtomicBool` per home. External producers ring with
Release only after publishing their payload; the ordinary slot head takes it
with Acquire before the existing ordered drains. Bounded queue suffixes rearm
the same bell. The private quiet poll loads it with Acquire, then reads actual
local Store, timer, port, profile, fiber, finalizer, code, halt and lifecycle
owners. It does not drain, collect, retire or reenter while Scratch is private.
The fitting effect owner reads its original ordered HostOp head and the
kernel's retained off-VM, relationship, spawn and migration custody. The poll
also reads the actual native-message and OS-signal queues, including messages
that have not yet become staged local heads. An online-count transition rings
every home after publication, and migration offers and replies ring their
destination home after successful queue insertion. A frozen virtual clock
cannot hide these physical acknowledgements.
The installed VM clock supplies the timer time and next correction check;
virtual-clock controls ring every home. An active tracing, profiling,
monitoring or msacc observer forces a real boundary. Physical Dispatcher
entries and logical reduction turns are separate: a quiet refill folds the
current reductions, resets the original virtual adjustment and budget,
records a context switch, and advances the logical slot clock without a new
lease. The existing non-Direct native return consumer remains for its actual
separate modes; Direct cannot enter that out-of-slot request path.
Direct binding names the exact integer product. A term-control head that is
building or ready for the same function cannot mask its integer artifact.

## Scoped transaction implementation

The next complete consumer is an ordinary local gen_server request, including
its client, OTP server loop, cached callback fun and reply. Ring qualifies the
shared receive/send and scalar-control boundary. This implementation target
amends the exit-only send, receive, fun and handler exclusions in sections
2.4 to 2.6. A process-owned native stack and direct machine links are not
prerequisites for this consumer. The broader ABI 4.0 proposal remains separate.
Neither an interpreted callback suffix nor the existing ABI 3.0 callback
fixture establishes complete native transaction coverage.

### Product and source plan

Use a distinct `ScopedTransactionAbi35` product, ABI 3.5, persistent
discriminant 11, with entry, body and operation-thunk roles 24, 25 and 26.
Keep retired and rejected identities unrecognized, ABI 4.0's discriminant 9
reserved, and the current integer and ABI 3.0 products unchanged. The candidate
lives behind the backend's direct default-off `scoped-transaction-jit`
feature until its complete consumer passes qualification. This is an
implementation contract, not available runtime support.

An owned transaction plan consumes the original `CompilerExecutionIr` and
shared must-initialized analysis. One function artifact owns its entry and
qualified source ordinals; returned suffixes do not create artifacts or build
attempts. Entry prerequisites include exact source, frame, handler, initialized
live registers, remaining debit and instruction steps. Model post-call X
clobber and every applicable predecessor, including exceptional restoration.
Physical nil is not initialization evidence. Unproven paths stay bytecode.

Reference guards use the original `IsReference` primitive, including the
reply path in `gen:reply/2`; observed entry alone does not establish that a
guard completed. Selected MFA children retain the exact published callable
generation before their private Task is published, following direct-spawn
admission. A changed or unpublished current module keeps the already resolved
activated owner. Native eligibility consumes that existing code authority;
it does not supply another generation owner or change spawn admission policy.

The plan separates generated Small arithmetic/control, ordered pure transfer
prefixes, canonical operation frontiers and exact cold publication exits.
Transfer prefixes use sealed source recipes, not a dynamic log. Preserve
sequential aliases and publish only completed transfers. A non-Small operand
or overflow stops before its arithmetic source with original operands intact.
Only proven nonallocating moves and initialization belong in a prefix;
binding-owned literal resolution cannot be assumed nonallocating. Frame
opening, Deallocate, Trim and heap admission remain canonical frontiers.
Register extents derive from the actual source, including OTP functions with
larger frames and call arities than the bounded integer product permits.

### Scoped helper and canonical state

Retain a closed entry/body/thunk graph. The signatures are
`entry(runtime*, code*, frame*) -> u32` and
`operation(runtime*, code*, frame*, frontier_ordinal: u32) -> u32`.
Only the thunk calls the installed operation pointer. The runtime prefix
retains that pointer and the original epoch, trace-generation and debugger
observations. The code prefix borrows the exact function plan. The frame
borrows the original Dispatcher scope and contains a fixed exchange of at
most two Small inputs and one arithmetic result, with source/prefix ordinal,
paid phase, reductions, instruction steps and validity masks. This exchange
owns no terms or roots. Larger intervals decline before mutation. Actual Rust
sizes, offsets, alignments and field meanings determine a new layout
fingerprint and artifact-key domain; ABI 3.0 is not reinterpreted.

The helper qualifies its sealed frontier and invokes the original typed
`op_*` primitive directly, without `dispatch_instr` or another general opcode
match. Original BIF settlement and successful-instruction postludes remain
authoritative. Return-frame nomination remains after the raw operation and
before settlement, including
pending calls. Fitting synchronous BIF completion retains its original
continuation.

Keep fresh-entry qualification and synchronized source checks. Remove an
immediate repeated shape check only for the same ordinal with no intervening
publication or mutation. Fused scalar/prefix publication can reach a different
frontier and retains its qualification there. FrameTransfer::Preserve alone
does not establish which semantic action ran or its successor initialization.
After a committed operation, publish canonical IP, reductions and the resolved
ordinal before successor qualification. A failed successor qualification or
absent sealed successor hands off without replaying the operation.

One complete Rust panic boundary inside the C helper covers synchronization,
publication, execution, settlement, observation refresh and next-input
preparation. Preserve an already seated pending outcome beside the panic for
postlease retirement. A rejected duplicate panic payload remains bound until
abort; it must not be destroyed inside the lender.

Before a helper or cold exit, publish completed scalar writes,
pure transfers, exact canonical X/Y geometry, source, steps and paid phase.
Count every source instruction, including zero-cost instructions, and retain
the original slot step cap, allocation pressure and preemption ordering.
Observe code epoch and independent trace generation with Acquire at elided
call edges, retaining actual debugger, breakpoint, local code-query and BIF
intercept gates from canonical call preflight.

Arbitrary terms, handlers, mailbox cursor and effects remain in their current
owners. End term views before allocation, collection, suspension or reentry.
Collection, an interpreted child or an owner change ends machine execution;
original pending holders retain requests and paid receipts. Continue only
with unchanged owner and a sealed successor. Completed effects do not replay.
Preserve Send, Receive and Timeout saved-call events at their actual commits,
and retire caught panics and displaced user values after the heap lender ends.
The new helper signature needs its own emitted-call, loader and scoped-entry
qualification; existing unsafe entry authority does not supply that evidence.

The adjacent projection experiment is rejected and removed. Its modest
ordinary-path observations do not justify its control code and native
regressions; the [measurement report](../perf/runs/scoped-transaction-2026-10-28.md#adjacent-projection-experiment)
retains the bounded result. It is not the next execution boundary.

### Fresh source entry

An interpreted child needs no rootless caller attachment for this product.
Canonical return already restores X0, caller source, Y watermark and exact
module owner. A scalar one-shot nomination bit on the actual return frame
identifies a transaction-native caller without retaining a bank, packet,
binding or invocation identity. Unrelated frames leave it false and acquire
no new service locks or directory probes.

After popping the frame, keep the hint only in the current Dispatcher. Offer
fresh source entry after ordinary restoration, trace, budget, stop-signal and
successful-instruction postlude processing all complete. Any yield, service,
sentinel return or exception discards the hint and continues through ordinary
bytecode; count that interval as fallback. Refusal consumes the offer without
probing again at the same instruction. Later genuine handoffs may offer
again. Pending operations offer only through their canonical completion
owner, after commit and postlude. When that completion requires same-slot
source retirement, the exact one-shot source follows the existing resident
continuation until retirement completes; qualification then runs afresh.
An ordinary service or yield still discards the offer. An IP alone never
authorizes replay or completion. Preserve existing ABI 3.0 attachments and
integer bank/retirement owners until their complete supported boundaries are
replaced.

### Complete consumer and qualification

Join client Catch/CatchEnd, returning local and fun calls, normal Try/TryEnd,
monitor/demonitor, send/3, marker lifecycle, WaitTimeout/Timeout, list/tuple
operations, server receive/control and callback arithmetic. Actual exceptions
leave generated code through the existing unwind and catch-result owners.
Exercise timeout, zero receive, late reply, cancellation, moving collection,
trace takeover, reload and Rust/BEAM reentry through those same consumers.

The default-policy diagnostic and lowered real sources establish admission
gaps, not a gain prediction. Measure actual generated intervals, helper counts,
fresh-entry attempts/refusals, binding and service costs, unrelated-return
controls and complete original request/ring CPU and instructions. Qualify the
ordinary CLI factory and cold activation before promoting the candidate.
Retain the bounded integer product until a complete replacement is demonstrated.

## 1. Pre-cut native boundary attribution

The measurements and source locations in this section describe the frozen
boundary before the current-ABI consumer cut. They remain the comparison
point for the proposed stack, link and helper work below.

### 1.1 Publication and re-collection (F1, M7)

A native activation keeps its parents in a two-word record bank `[caller Y0,
return coordinate]` (`crates/dreamvm-native-statepoint/src/integer_recursion_parents.rs:17-21`,
`:59-64`) held in invocation scratch with no term ownership
(`crates/dreamvm-jit-cranelift/src/native_code_service/execution_word_invocation.rs:745-800`).
Every exit other than Return and Refused calls
`NativeLocalCallLoan::publish_before_instruction`
(`crates/dreamvm-interp/src/selected_native_entry.rs:3004`), which validates
each parent's action edge and pushes a `ReturnFrame` and its Y word per parent
(`:3133-3163`). Every resume rebuilds the bank from those interpreter frames:
`loan.frame` re-reads the current frame (`:2850`), `loan.parent(i)` re-reads
each parent (`:2922`), the packet re-encodes and `verify_parent_records`
binary-searches every coordinate (`execution_word_invocation.rs:873-915`,
`integer_recursion_parents.rs:252-283`). Fib 32: 3,521 publications and 65,351
`push_return_frame` calls, 18.6 records per yield, about 24k instructions per
yield and resume.

The cause is the rule that GC, introspection and purge walk only the
interpreter stack: `gc_root_authorities` destructures `ProcessImpl` into flat
`x_regs`/`y_stack` roots (`crates/dreamvm-interp/src/lib.rs:6012`), `process_info`
frame items walk `call_stack` (`crates/dreamvm-interp/src/resident/introspect.rs:804-960`),
and `scan_process_code` walks the current IP, `dispatch_module`, each
`ReturnFrame::return_module` and the catch stack
(`crates/dreamvm-interp/src/intercept/service_intercepts.rs:2976-3020`).

### 1.2 The slot round trip (F2, M6)

The interpreter stashes a native entry request as
`InterpError::NativeLocalCallEntryRequested` and yields the slot
(`crates/dreamvm-sched/src/run_loop/mod.rs:9799-9841`). The scheduler drives
native code outside the dispatcher (`drive_native_local_call`,
`crates/dreamvm-sched/src/process_kernel/kernel/drive.rs:33-138`), parks the
continuation in `Task::pending_native_execution`
(`crates/dreamvm-sched/src/task.rs:4486`), re-drives a slot to settle it, and on
the next slot calls `resume_in_scope` (`run_loop/mod.rs:7442-7470`) with an
`Instant::now()` per resume. A budget yield then ends the slot through the
ordinary epilogue (`:7525-7535`). Every real slot runs the whole head of
`run_one_slot` (`:5451` onwards): profile events, trace lifecycle, offline
transfers, trace retirements, port monitor DOWNs, crashdump, fiber cancels,
finalizers, owner exits, halt, timers, inbox drains. About 11k instructions
per yield; a native-loop call to an unprojected callee pays 2.15 slots and
29.7k instructions.

### 1.3 The host loop (E1, M8) and per-call facts (M8a)

Generated code returns Deopt (3) at every `call_ext` and `bs_*`
(`crates/dreamvm-jit-cranelift/src/execution_word_lowering/integer_body.rs:1241-1262`).
The host loop in `execute` (`execution_word_invocation.rs:916-1063`) rechecks
reductions, epoch and every parent record after each machine call
(`:958-964`), finds the site linearly, and emulates the callee as a Rust
projection: binary matching through `try_binary_operation`
(`selected_native_entry.rs:3290`), arithmetic leaves through `scalar_leaf`
(`execution_word_invocation.rs:465-515`), and two fixed BIF projections. The
callee never runs as native code. The external entry debit is re-derived per
call (`external_call_entry_cost`, `selected_native_entry.rs:3434-3491`):
`function_at_ip`, instruction fetch, `saved_call_dispatch` and two MFA probes.
ADR 0053 forbids imports and helper relocations, and the loader enforces it
(`crates/dreamvm-jit-cranelift/src/compiler/artifact_plan.rs:1102-1197`,
`safe_artifact_loader.rs:3097`, `:3204-3237`). The helper catalog exists only
for inspection (`crates/dreamvm-native-code/src/helper.rs:10-17`, 69 entries,
no consumer in the integer product).

### 1.4 Coverage

`validate_integer_instruction` (`integer_body.rs:1563-1672`) admits moves,
small arithmetic and comparisons, `select_val` on smalls, local `call` and
`call_only` of arity 1 or 2 inside one recursion SCC, and one-word Y frames.
Everything else is refused: funs, `apply`, receive, send, non-SCC local calls,
compound values in registers that the code inspects, and every BIF loop. The
basket rows that matter need only three widenings (section 2.6).

### 1.5 What the deleted products already proved

The historical default (`a166b7991`, deleted by `d2333aa0c`) continued a quiet
budget yield in place through `FastResumeProbe`, a type-erased
`*const Scheduler` read of the run queue and inboxes behind `unsafe-jit`: Fib
-17.18 percent instructions, external calls -7.47 percent. Its per-MFA
dispatch slots (`e3f578d6e`) cost about 2.25 instructions per crossing
(`docs/perf/runs/a0-dispatch-slot-2026-07-17.md` at `2eb4e96da`). Both rested on
owners the C1 and C3 cuts deleted: a raw scheduler pointer, per-hook dispatch
tables, epoch-wide cache clears, and a rule that native code never held frames
across a collection (whole-region replay instead). Its reductions were not
OTP's (742.9M on Fib 37 against 156.35M) and it re-armed 4,096 reductions per
burst without counting switches. S4 keeps the cheap mechanisms and replaces
every assumption.

## 2. Design

### 2.1 Current-ABI frame consumer: retain the integer bank across real yields

The bounded cut keeps the current `ExecutionWordIntegerMachineChildAbi21` product
and its admitted operations and bounded parent capacity. Its X, current Y and
parent banks become process-owned storage that survives a real budget yield.
GC visits that storage directly. Before ordinary bytecode, an interpreted
callee, deopt or a frame observer runs, the owner materializes the entire
native extent through the existing interpreter publication path. This cut
needs neither mixed native/interpreter extents nor a new ABI, helper, link
cell, stack-growth policy or code-lifetime authority.

**The values are not restricted to Small.** In scalar mode, publication tags
scalar machine values as canonical Small words. In tagged mode, the same
stores preserve canonical execution words, including descriptor-backed terms.
The current `rec_hold:hold/2` fixture retains its opaque second argument in
every recursive parent's Y0. The native service test
`real_scheduler_opaque_parent_survives_yield_and_major_gc` supplies a tuple
containing another tuple and a binary, forces a major collection after an
actual native yield and before native resume, observes the frozen parent
word change when GC moves the value, and checks the returned value. The
process-owned bank supplies those roots without publishing interpreter
parents at each yield. The real debugger fixture also asserts that its
requester encounters a frozen bank before asking for frame observations.
The companion minor-GC fixture uses the selected system-task request,
observes a completed minor pass through the heap's minor counter, and
checks the same frozen-parent rewrite before native resume.

**Physical owner and live extents.** Keep the bank with the existing
`ProcessImpl::native_local_call` state. Allocate it lazily for an admitted
invocation. Use `ExecutionWord` cells for the fixed current X/Y banks and a
contiguous parent bank with the existing two-word layout: a term-bearing Y0
followed by a `u64` return coordinate. A `repr(C)` typed parent keeps those
fields at the existing offsets. Size and alignment checks qualify the layout
against the emitted stores. Return coordinates and the four metadata words
are scalar data, never roots.

At a generated exit, qualify the exact sealed site, current frame extent,
initialized/live register inventory and active parent prefix before making
the bank available to GC. Typed storage alone does not establish term
validity. An uninitialized active Y cell is NonValue and is absent from the
term inventory; inactive parents and dead register cells are absent too.
Parent coordinates remain independent of heap relocation. Keep one extent
and source/debit authority with the bank, rather than another copy of the
existing `NativeLocalCallState` fields.

Before freezing a sealed site, normalize current X cells omitted from its
root inventory to nil and omitted current Y cells to NonValue. A `Return`
can poll after `Deallocate` closes the frame without clearing its old Y0;
GC correctly skips that inactive cell, while later frame materialization
still decodes the complete physical current bank. Normalizing at freeze
keeps both consumers on the same live-role contract without rooting dead
terms. The real `rec_hold` unwind tests collect at that inactive-Y yield,
then force the existing trace/code barrier before native resume to exercise
canonical materialization of the moved opaque parent.

**Safe lending.** The current `NativeLocalCallReader` holds
`&ProcessImpl`. That reference cannot coexist with generated writes into a
bank newly stored inside the same process. Split the actual process fields:
lend the bank mutably beside a reader borrowing only its immutable projection
inputs, including the BIF table, code epoch, admission gates, trace state and
semantic identity. No shared whole-process reader remains live during the
machine call. End the reader, term read scope and entry inputs before quiet
accounting or any process-wide access, then reconstruct the next invocation's
pointers from a fresh mutable bank loan. Keep the existing audited machine
entry seam; add no unsafe block to bypass this split.

The entry adapter may obtain raw pointers to the typed bank with safe pointer
casts while retaining its exclusive loan. Rust validation must use typed
field access. In particular, the current parent verifier's `&[u64]` input
does not justify fabricating such a slice over typed records. Adapt its
coordinate/action access to the actual records or a narrow coordinate
iterator. Delete the raw/decoded parent mirror instead of preserving a second
term-bearing bank for that verifier.

**Root and stack consumers.** Extend `gc_root_authorities`,
`visit_execution_roots_mut` and `execution_root_counts` together. Visit exactly
the live typed X/Y cells and active parents, alongside the interpreted prefix
and the existing saved-register and catch roots. Retire only canonical cells
whose authority moved to the bank. Preserve the Y retention ceilings of
surviving return and catch records; truncating to `base_y` can discard a
debugger's saved X bank above that boundary.

At freeze, update the process's logical source and stack summary. The logical
stack cost includes parent continuation words as well as Y words, using the
same count as materialized frames. `stack_size`, memory reporting, GC sizing
and `max_heap_size` must not treat native capacity as live BEAM stack usage or
omit continuation words. On schedule-in, patch the new budget into the bank
without replaying its paid instruction or changing its original observed code
epoch. A collection rewrites the authoritative term cells; resume uses those
cells directly, with no canonical reload.

**One-way materialization and retirement.** Retain the current preadmission
of interpreter X/Y/return-frame capacity so fallback needs no fresh
allocation. Before any ordinary instruction, exception unwinding, debugger or
frame-formatting consumer, materialize the whole native extent once, with its
exact source, owner and paid debit. The interpreted prefix remains in its
current format, so catch depths and return-frame indexes do not change.
Include message-trace dumps and saved-context capture, not only
`process_info` frame items. Scalar observations and GC use the bank directly.
An unpublishable sole native authority is an implementation invariant failure;
it cannot become a catchable `system_limit` followed by stale bytecode.

Keep the existing Task continuation's exact `CodeBindingLease`. It already
owns the artifact, reconstruction packet and generation through suspension,
external-call return and cancellation. The process-owned bank contains data,
not another binding lease. The current product's parents all belong to the
same admitted binding, so purge can inspect that exact owner and the ordinary
prefix without decoding a second frame format. Preserve the existing purge
charges and generation check. Materialization, exit and hibernation invalidate
the bank's execution state; retire the original executable control through the
existing Task retirement boundary, outside the heap and resident guards.
External calls outside section 2.1.1's qualified retention path materialize
and use the existing parked-caller bridge.

**Deletion and acceptance.** Delete full parent publication on a real budget
yield and the matching normal-resume `loan.frame`/`loan.parent` collection,
encoding and reconstruction. Fresh admission and intentional materialization
remain boundaries. A real budget yield/resume, including an intervening GC,
must publish and recollect zero parent frames. This does not claim the later
linked-call or mixed-extent laws.

The opaque-term fixture must demonstrate relocation and rewriting of the
frozen native slots before either materialization or native resume. Cover
major collection, the existing minor-collection path,
active-prefix/root-count agreement, capacity deopt, and shared compound
children. S5's later preserving minor collector must consume the same native
roots; implementing that collector is not a prerequisite for this cut. Also
compare deep frame observations, catches below native recursion, external
returns, trace and
code-generation changes against the interpreter and pinned OTP. Assert exact
reductions and logical stack/resource accounting across forced real yields.
Failure to provide the disjoint lender, complete root inventory,
allocation-free materialization or original binding lifetime stops this cut.

### 2.1.1 Current-ABI frame consumer: retain an external caller

The current integer product now retains one typed X/Y/parent bank across real
budget yields. Cold and unqualified `CallExt` sites and `CallExtOnly` still
publish that entire bank and park its original binding control while the
interpreter dispatches the callee. The qualified warmed non-tail `CallExt`
consumer keeps the same ABI and Task-owned `CodeBindingLease`, retaining the
caller's typed Y/parent extent across that actual external call and return. This replaces full-parent publication on that user-module
path, not through an inactive `NativeStack` or link-cell precursor. BIFs, NIFs,
autoload and other call targets still use the original interpreter dispatch;
the first cut materializes before a fallback target's first effect unless its
actual completion, trap and return paths also consume the retained caller.

The selected integer producer admits external calls in acyclic heads and
non-tail recursive members. It shares SCC discovery and frame-depth analysis
with the historical compiler, but only the integer-body selector admits a
member's non-tail `CallExt`. Historical compiler wrappers remain strict
because their emitter has no external context over a foreign member frame.
The integer lowerer and sealed statepoints remain the authorities for
initialized term uses, handler state, frame shape and a real zero-debit
successor. No separate fixture-shaped proof substitutes for those checks.

An external call can retain the current Y slots and a nonempty actual native
parent prefix. The recursive fixture exercises a member return followed by an
external call while ancestors remain active, and pauses at a base-clause
external call beneath those parents. A zero-argument external callee receives
no copy of the opaque term held in Y0 and the parents. An empty argument slice
fits the existing bank; the external argument domain now includes zero while
keeping its prior maximum. The integer artifact admission schema changes,
while its ABI, bank widths and debit rules stay unchanged. Nested native
callees continue to own separate active banks.

Qualification reuses the activated caller's existing immutable BIF-table
miss fact and positive remote-target cache under the current code epoch. Only
warmed nonintercept user-module sites retain their caller. Cold sites, cache
misses, changed epochs and intercepted modules materialize through the original
path. The Dispatcher requalifies the original source, owner, epoch, positive
target and trace/prebody gates before the call funnel can perform an effect.
A refusal uses the original Task control and packet to materialize the
unchanged source before retry, preserving its already paid debit.

When that exact callee already has a bound-ready integer product, the current
scoped Rust driver can commit the same ordinary user call and reopen a fresh
callee loan without returning to generic `CallExt` dispatch or repeating cold
nomination. Preferred prepared or term products must already have an exact
final refusal in their existing cold-entry rows; unobserved and warming
products still use the original probe. No generated link-cell ABI is added.

The transient entry permit retains only the original source, epoch and next
invocation proof. The candidate owns the singular entry request and binding.
Shared private qualification returns only the current callable and proof; its final recheck
constructs neither another request nor another dispatch-owner wrapper.
Ready admission uses ordinary preflight's existing empty-trace observation
frontier before the source debit. It passes that qualified outcome into the
shared call commit, while ordinary callers still run fresh fallible preflight.
A concurrent pattern publication after the frontier applies to subsequent
admissions; it cannot retroactively replace the admitted call with a deferred
trace service after its debit. The publisher's original code epoch barrier
still invalidates native execution and preserves later trace/profile hooks.
The same ordinary pending-control authority is checked again after this
frontier and before debit. A newly pending signal refuses the ready candidate
with the original source unpaid; ordinary dispatch resumes its existing
source-receipt and signal-boundary protocol. A normal exit arriving after an
ordinary unretained call's admission need not drain before callee entry: the
real native fallback preserves the same pending signal, stack and debit as
that interpreter control. The earlier ready admission also rejects a
predicted post-cost exhausted budget.
If that interruption publishes a paid local call, its existing move-only
receipt survives the extra retained-frame materialization attempt before
trace source settlement. This applies both to frame capture before an entry
holder exists and to an entry holder still building its source. Once the
frames are canonical, ordinary source settlement and emission keep their
existing charges; committed-entry and return services do not restore the
original call receipt.

Bank, frame, attachment and Task-vector reservations precede the original
unpaid call debit and shared user-call commit. Its local continuation uses the
existing `Box::new` abort-on-allocation-failure contract before effects; this
Box does not claim recoverable allocation refusal. A late qualification
refusal leaves the original source unpaid and ends the scope with the actual
candidate in the existing post-lease retirement seat. Only a successful
transfer parks the old control in the existing Task vector and iterates with
that retirement seat empty. Return and every decline end the scope, preserving
bounded Rust driver depth and the existing executable-retirement boundary.

The existing `NativeExternalCallerAttachment` is the move-only handoff. On a
qualified non-tail external site, preadmit the ordinary return frame,
attachment and bank storage before changing the native bank. Reuse
`freeze_integer_bank_before_instruction` and the original packet to seal its
source, live roles, paid debit and exact stack extent. Then move the call's
argument X prefix into the canonical interpreter registers and retire those X
roots from the native bank. Move the frozen Y/parent bank and active state into
the attachment. The current `pending_external` holder owns it until ordinary
dispatch commits; the user call then moves it into the actual
`ReturnFrame::native_caller`. A refusal before ordinary dispatch materializes through the
exact bank and Task control; no callee effect is replayed. `CallExtOnly`
continues to publish its bank through the existing publisher. Its dispatch
installs no return frame and `commit_native_external_caller` drops the pending
attachment; a retained tail caller therefore needs a later real marker with
complete return, GC, observer, unwind and purge consumers. This cut does not
invent that marker or claim to remove tail publication.

The process may now have one active bank and older frozen banks in pending or
frame-attached controls. Its root visitor and root counts walk every actual
bank, using each bank's sealed live X/Y masks and parent prefix, alongside the
ordinary interpreter prefix. A newly nominated native callee receives a fresh
active bank, so native, interpreted and native extents can nest without
overwriting an ancestor. The attached return frame and original Task control
join by the same exact invocation and stack order already used on return. The
Task continuation remains the sole binding lease and packet owner; the process
holds only term words, scalar coordinates, the original dispatch owner and
the attached return custody. No `CodeBindingLease` enters `dreamvm-interp`.
Fresh bank capacity and the return frame's place in the stack are admitted
before the existing caller bank moves; failure leaves the caller and its
control intact. The process native-call control records the exact missing return-frame storage
reserved for retained attachments. Ordinary return-stack growth preserves that
slack before its existing infallible mutation; explicit fallible reservations
include it as well. Pop, truncation, return and one-way materialization release
the corresponding reservation. At handoff the original physical Y extent is
replaced by preadmitted nil holes above the surviving interpreter prefix.
The live terms belong solely to the retained bank. These inert holes preserve
all callee physical-Y receipts and count toward the actual stack extent. Their
initialization still costs O(depth); this cut removes parent publication and
resume collection, not every depth-dependent operation. Frame observers fill
those fixed holes through the original verified publisher and splice only
return metadata below the live callee. Catch, trace, callback and nested-native
return depths are repaired before any canonical walker proceeds. Existing
callback effects materialize first, before creating external scalar depth
receipts. Loaded NIF entry instructions materialize before instruction debit
and provider effects, including entries reached through local calls. The logical BEAM stack words remain those of the sealed source.
Every bank normalizes dead X to nil and inactive Y to
NonValue before becoming a GC-visible attachment. The call's sealed
continuation roles, not its pre-call live-X mask or every physical cell,
select suspended caller roots. Return moves X0 from the callee's canonical
register into the restored bank, retires its former canonical root, and makes
the other native X cells nil before any later whole-bank materialization. A
nested callee's minor or major GC must rewrite every retained live bank
without decoding a dead descriptor word on its eventual return or
observation. The active Y, parent and return words continue to count toward
the process's logical `stack_size`,
memory, GC geometry and `max_heap_size` beside interpreted frames. The
ordinary catch and saved-X retention ceilings must include those interleaved
extents, and a materializer must update catch and return indexes before any
frame walker uses them. A newly allocated bank is a real cost of nested native
entry, so the first cut's benefit needs a matched external-call workload and
publication counters rather than an assumed gain.

On normal return the interpreter takes the original attachment from the
actual return frame, restores X0 into that caller's bank, and requests
Dispatcher re-entry with the same Task control. It does not reconstruct its
native parents from interpreter frames. A frame observer takes the original
control through the scheduler, materializes attached runs in stack order with
the packet's verified publisher, and retires that control before ordinary
frame inspection. Exception unwind must request this materialization before
its resident stacktrace and catch plan reads or truncates an attached return
frame; the existing scheduler-owned resident-exception unwind boundary can
service that request and retry the unchanged exception. When an older bank
inserts return metadata, rebase younger frame-attached and active callers and
the still-pending external caller. The pending caller's canonical prefix must
include the older caller's original return frame before its own publisher can
truncate that prefix; the external call need not have committed yet.
Soft and hard purge
inspect the original return-module owner in each attached frame and the Task's exact
binding control. Exit, hibernate and cancelled calls retire both attached
bank and control at their existing terminal boundary. Attachment destruction
marks its original control for retirement. Its last executable drop occurs only
after resident and heap custody restore. A pending retirement vetoes quiet
native refill and reaches that existing drain, bounding parked boxes across
repeated calls without changing integer-only quiet continuation. Materialization is a
one-way transfer; it cannot leave a second rooted copy or continue with a stale
canonical stack after refusal.

This cut is complete only when non-tail external calls, BIF and intercept
fallback, nested native callees, moving GC, frame observation, exception
unwind, purge, cancellation and allocation refusal consume attached banks
correctly, while tail calls retain the existing publication path. The active `frozen_bank()` selector remains specific to the current
activation; root consumers separately visit actual pending and frame-attached
banks. Stopped diagnostic rendering qualifies each retained extent through its
original parked control and packet instead of assuming canonical parents.
The existing
attachment and parked Task control remain live after this cut; their deletion
belongs to the later linked product.

Exact accounting tests separate semantic instruction debits from physical
collection work. Native parent storage can avoid collections triggered by
canonical stack growth, so equal BEAM work need not have equal total GC
charges. The existing collector observation records each completed pass's
kind and kept words. Tests require one ordinary pass per observed snapshot,
match the pass count against VM collection accounting, and apply production
`gc_cost` to each pass separately. They compare semantic debits exactly and
conserve each product's total as those debits plus its actual observed GC
cost. Aggregated kept words cannot replace per-pass costs because OTP floors
each collection's charge independently.

### 2.1.2 First machine-link candidate: one entered child

This is a proposed proof boundary, not current production or full L3/S4
closure. The first consumer is one real non-tail external user-module
`CallExt` to a published native integer packet with no external calls. The
child may recurse locally and retain an opaque argument across an actual
slot end. Only one cross-binding machine call may be outstanding. Miss,
epoch mismatch, unsupported shape or capacity refusal takes ordinary
`CallOut` before commitment. A packed `NativeStack` is not a prerequisite.
The selected producer is `execution_word_lowering/integer_body.rs`, not
retired `compiler/lowering.rs`. A ready driver that runs after native exit
and the bank loan ends is neither a machine link nor a live caller frame.

**Entry and synchronous return.** Before entry, admit the child bank, caller
attachment, eventual ordinary return frame, canonical materialization slack
and Task control seats. Generated code loads one immutable target, guards
its bounds, null, kind and epoch, spills caller successor-live roles, pays
the target-dependent original debit exactly once and performs the
source-qualified poll. It records an exact borrowed child view and an
already-started caller receipt, then actually calls the target entry with
the child bank and context. Entry, code and view must come from that same
target. Synchronous success consumes the child's real X0, clobbers other X
registers and continues the caller without a native exit. Child Yield,
Interrupt or Deopt propagates the child exit and top binding unchanged;
caller bookkeeping must not overwrite the stopped child state.

**Escape and ownership.** All machine frames unwind first. Before GC, frame
observation, resident release or bytecode execution, consume the receipt to
transfer the already-owned exact child request and binding, move the
caller bank into the existing
`NativeExternalCallerAttachment`, install the ordinary cross-module
`ReturnFrame::return_module` from the caller's Task control owner, install
the child's actual active frozen state and continuation, and park the caller
in `Task::parked_native_callers`. Reuse the move-only continuation's request,
packet and `CodeBindingLease`. This needs a dedicated already-started-call
commit: `commit_ready_native_external_call` requalifies a new call and pays
its debit, so invoking it here would replay a committed boundary. Never
re-resolve an MFA or replay stale source state after child execution.
`restore_native_external_caller` and `materialize_retained_native_caller`
consume the actual retained root extents.

No pin or escape conversion may require fallible growth after the child has
executed. If conversion refuses, materialize or terminate through the
existing incident policy before barrier acknowledgement; never replay
`CallExt`. Normalize dead caller X and inactive Y. Root successor-live caller
Y, active parents and the child stopped-site roles, with identical count
planner and visitor extents. Logical stack occupancy includes both bindings'
live Y and continuations, not reserved bank capacity. Fresh resume derives
pointers under fresh leases; no address, machine frame or loan survives a
schedule. Cancellation, exception, hibernate and terminal paths retire the
original controls outside the heap loan.

**Two lifetime owners.** Prepare the ordinary child request, including its
`CallableGenerationLease` through `ExecutionModuleDispatchBorrow`, and its
exact `CodeBindingLease` eagerly while the native service is Open. Retain
both invocation-locally under the qualified parent run. Binding lifetime
alone is not entry permission. On entered escape transfer those same
owners without resolution, weak upgrade or a new Closing admission.
Unused child owners drop after the read/bank loan and before quiet refill,
CPC, observation or resident release. Reprepare after a successful refill.
No unused child enters process frame inventory. This bounded eager design
needs neither the later deferred pin protocol nor a new close barrier.
The broader borrow-and-pin proposal remains separate.

**Qualification before execution.** Existing closed-local-body entry safety
does not cover a foreign binding target. `validate_completed_clif` external
symbol checks do not prove indirect pointer provenance. Both the producer
and an independent consumer must inspect the completed entire call inventory,
including unreachable blocks: designated code-context cell provenance;
bounds, null, kind and epoch guards; entry, code and view from the same
target; exact signature and child frame; caller spill, debit, continuation
and escaping-child publication. Reject unrelated indirect, tail and
exception call forms. Seal the exact object/product commitment and mutate
operands, offsets, signatures, guards and stores to test refusal. This
broadens the machine-entry safety contract and needs its own scoped proof.
No Rust helper callback, unused helper slot or new exit kind is needed for
this vertical. ADR 0062 alone grants no unsafe authority; helper bridges
need separate ADR 0009 qualification, with no standing grant from ADR 0054
or a lifetime tournament.

**Evidence gate.** Use real BEAM fixtures with opaque caller Y, child
allocation, local recursive child roots, forced actual slot end, nested minor
and major GC, fresh resume, return, deopt, exception, frame observation,
trace, reload, soft/hard purge and close with both unused prepared and entered child owners. Compare results,
debits, reductions, context switches and stack/resource controls with the
interpreter and pinned OTP 29.0.5. Test-only evidence must observe the actual
emitted indirect call and zero native exits on synchronous success; host
projection and ready transfer cannot count. Measure against the current
arithmetic projection, even if the candidate loses. Delete ready/projection
paths only for replaced sites; ordinary `CallOut` remains the semantic
fallback. A fully qualified integer ABI cuts over directly without another
production selector. Broader stack and helper work below remains future work.

### 2.1.3 Later native stack and broader cross-binding calls

The whole-S4 product generalizes those retained runs to records in a
process-owned `NativeStack`, in OTP stack order. Each record is `[header,
Y0 .. Yn-1]`. The header is an immediate-tagged word holding the return
coordinate and `n`, so the collector can never follow it. The interpreter's
logical stack refers to a run of native records through a `NativeRun` marker.
The collector walks the segment directly. Other frame observers materialize
through the packet-qualified publication path before using their existing
canonical walkers. The segment is process data, not machine state: no machine
address, register or borrow survives a generated exit, slot end or migration.
The current product's typed parent records cannot be reinterpreted as this
future record format; changing that representation requires a new sealed
product and a complete consumer switch.

**Evidence for the choice.** The outline offered two options: a walkable frame
kind that every observer understands, or lazy publication on demand. The
selected design is the second, applied to a retained segment, because:

1. **The collector must walk native records either way.** Collecting helpers
   (allocation, binary match, GC BIFs, section 2.4) run collections while
   native records are live. N3 is a requirement of part D regardless of how
   observers are served.
2. **Every other observer is cold.** On every basket row, frame observers per
   op are zero: `process_info` frame items, purge, debugger and exception
   unwinding through native frames do not occur in the measured loops. They
   arrive as signals or system tasks, which end the slot anyway (2.2), so
   materialization costs one O(depth) conversion per observation, exactly
   today's per-yield cost paid only when someone looks.
3. **Teaching every walker a second frame kind duplicates OTP-format logic.**
   `current_stacktrace`, `backtrace`, `current_location`, purge attribution
   and catch-stack unwinding are differential-tested against pinned OTP on
   interpreter frames. A second decoder per walker is six places to diverge.
   Materialization reuses the one verified path; the verifiers that run on
   every resume today run only when an observer materializes.
4. **Publishing at every real slot end (the outline's part B) still costs
   O(depth) per real switch, per deopt and per native-to-interpreter handoff.**
   The handoff case is the 29.7k native-loop call (L4), and deopt is the
   noninteger and overflow fallback. A retained segment makes all three O(1):
   only the top record converts.

**Runs and markers.** A run is a maximal sequence of native records entered
from the dispatcher. Interpreted code above a run returns into it through its
`NativeRun` marker frame; a native callout leaves its surviving caller records
in the run and installs a marker. A tail call removes its current record but
must keep a marker when native parents remain. Runs and markers nest in call
order, so a return or unwind always finds the top surviving native run. The
current-ABI cut keeps each run in its original typed bank and attachment;
the later product may store them in one process-owned segment. In both cases
each extent has exactly one term-root authority.

**Bindings.** Process records name their exact run and source generation but
do not own a native service lease. The Task's move-only continuation remains
the sole owner of each run's original `CodeBindingLease` and packet. The later
direct-link product may add a Task-owned list of borrowed view ids for the
current slot and pinned leases at a real slot end, paired with scalar run/link
positions in the process segment. A same-binding recursion adds no binding
owner. The slot epilogue must pin each borrowed link before its view can
retire. Materialization, purge attribution and return-resume join the segment
to those exact Task controls, so a cross-module `ReturnFrame` receives its
actual caller module rather than the current `dispatch_module`. If that join
cannot be made without a second lease owner or a raw service address, direct
links stop at the current interpreter callout boundary.

**Stack accounting.** The frame context carries the segment's record count and
Y-word count, maintained by generated code at push and pop. `stack_size`,
`memory`, `total_heap_size` and the collector's stack-word input
(`grow_stack_words`, `lib.rs:6223`) add the segment's Y words exactly as the
materialized frames would. Segment growth goes through a helper that applies
the interpreter's stack growth and `max_heap_size` check, so deep native
recursion is killed at the same depth as interpreted recursion.

**What materializes.** `current_function`, `current_location`,
`current_stacktrace`, `backtrace`, the purge scan, the debugger, exception
unwinding that reaches a marker, and native re-entry refused by admission
(trace or `save_calls` became active). `erlang:hibernate/3` and process exit
drop the segment and its Task-owned controls without materializing.
`garbage_collect`,
`stack_size`, `memory` and heap sizes read the segment without materializing.

### 2.2 In-slot continuation

The current Direct integer product already refills a quiet budget inside the
held Dispatcher scope. Its live readiness check reads the resident store,
current process, timer, slot-local work, code and lifecycle owners, and the
per-home `AtomicBool` doorbell. Producers ring that bell with Release after
publishing external work. The ordinary slot head takes it with Acquire before
its existing ordered drains; the quiet poll loads it with Acquire and drains
nothing. Bounded suffixes rearm it. The current-ABI boundary above names the
less common retained and raw-queue owners that must also remain visible.

The shared budget-turn accounting folds actual reductions and advances the
logical slot clock and context-switch count whether the resident was physically
re-picked or refilled in place. It retains the remaining budget on a cold
handoff. A runnable sibling, due timer, staged arrival, process-local work,
boundary GC, tracing or monitoring makes the poll decline, so the real slot
head services it. The installed clock and virtual-clock controls participate
in that same readiness decision. A successful refill keeps the same exclusive
loan and does not invoke a second Dispatcher entry, release the resident,
drain work or move a machine frame across a yield.

The later linked product reuses this accepted continuation and accounting
boundary. It must not add a second doorbell, cached readiness snapshot or
borrowed scheduler pointer to keep a linked call running.

### 2.3 Link cells

Each `call_ext`, `call_ext_only` and `call_ext_last` site in a native binding
view owns one `LinkCell` in that view's code context. The view is VM-local
(ADR 0050), so cells are VM-local data next to VM-neutral text; there is no
per-scheduler table.

```text
call site k:
    t = load cell[k].target                     ; Acquire
    if t == null or t.epoch != observed_epoch: status = LINK_MISS(k); dispatch on status
    match t.kind:
        Native:  reductions -= t.entry_debit; poll
                 push return coordinate into the caller header (non-tail)
                 if link_depth < LINK_DEPTH_MAX: call t.entry(runtime, t.code, frame)
                 else: exit LinkedCall(t)       ; the dispatcher's loop enters it
        Bif:     helper BIF_CALL(t.bif, args)   ; section 2.4
        CallOut: exit CallOut(k)                ; ordinary dispatch, in slot
```

- **Target.** An immutable `LinkTarget { epoch, kind, entry_debit, entry, code,
  view }`, allocated when a cell binds and retired under the slot barrier
  below. A rebind publishes a new pointer; readers never see a torn pair.
- **Epoch.** `observed_epoch` is the `CodeLoadEpoch` value (`crates/dreamvm-interp/src/lib.rs:8262-8302`)
  that the activation observed at entry and refreshes when a poll sees it
  move. OTP uses the analogous active code index: JIT code dispatches through
  `addresses[active_code_ix]` with the index cached in a register that is
  reloaded at schedule-in and on leaving runtime calls
  (`erts/emulator/beam/jit/x86/instr_call.cpp:120-124`,
  `process_main.cpp:289-300`, `beam_asm.hpp:853-862`). A call that races a
  commit on another thread uses the old resolution in both systems.
- **Miss.** `LINK_MISS(k)` resolves through the interpreter's own rules:
  `resolve_direct_mfa_target` (`lib.rs:8372-8420`) for an export, the BIF
  table for a BIF, and the entry debit through the interpreter's
  `select_original_entry_debit`. It binds `Native` only for a current export
  whose callee has a published binding view and is admissible (no trace
  pattern on it, no profile session); `Bif` for a BIF whose class is
  helper-callable; `CallOut` for everything else (undefined function,
  `on_load` pending, traced callee, Rustler NIF, unadmitted callee). A pending
  compilation leaves the cell unbound so the call links once the text exists;
  a settled refusal binds `CallOut` for the epoch. This mirrors the
  interpreter call-site cache (`crates/dreamvm-code-server/src/activated_module.rs:357-398`),
  which binds only positive results.
- **Depth.** Cross-binding calls nest machine frames; same-binding recursion
  does not (the body is a dispatch loop over the segment). `LINK_DEPTH_MAX`
  bounds the machine stack; past it the call returns `LinkedCall` to the
  dispatcher's native loop, which enters the callee as a fresh run on the same
  segment. Returns from a callee whose caller's machine frame is gone go
  through the same loop: it reads the top link and re-enters the caller's text
  at the header coordinate.

**Code lifetime under link cells.** An in-slot activation borrows its binding
view by id, with no atomic per call. The borrowed ids and later pinned leases
belong to the Task control paired to the process's scalar link positions.
Retirement requires a slot barrier analogous to OTP's
`erts_schedule_code_barrier` (called from pinned OTP's
`erts/emulator/beam/beam_bif_load.c` at the code-commit boundary):

1. Publish close or rebind, then ring all affected homes. Retain both
   Closing views and replaced immutable targets until readers quiesce;
   repeated rebind in an Open view must not free an Acquire-loaded target.
2. End machine execution and bank/read borrows, pin surviving entered extents
   into their Task controls, then acknowledge the scheduler generation.
   Quiet logical budget refill is not quiescence.
3. Retire only after affected readers acknowledge and leases permit it.
   Idle homes acknowledge only when no old reader exists; offline homes drain
   or transfer readers before acknowledgement. Newly registered homes join
   after the published generation and cannot acquire old targets. Shutdown
   drains or discards entered extents before service/view teardown.

Targets hold borrowed ids/addresses, never strong callee-view or callable
leases: otherwise idle cells pin generations and cycles such as A to B to A
cannot retire. Retired-target capacity is bounded and accounted; exhaustion
refuses binding. Entry retains a live service-side capability through the
pin/acknowledgement epilogue. Existing continuations' weak service reference
and an upgrade dropped before entry are insufficient after a child executes.
The already-entered witness joins both callable and native owners as required
by section 2.1.2. Pinning while Closing converts that witnessed borrow, never
opens new admission. Purge scans surviving entered extents before releasing
the last callable owner, and hard purge kills the process before its pins drop.

**Upgrade semantics.** A fully qualified call goes through its cell and
therefore to the current version; a local call is a direct branch in the
caller's text and stays in its version until purge. OTP enforces the same
split purely by instruction encoding (`instr_call.cpp:76-91` against
`:120-142`; interpreter `emu/macros.tab:168-196`).

**Trace, `save_calls`, `error_handler`.**

- Global call trace in OTP replaces the export entry's address with a
  breakpoint trampoline (`erl_bif_trace.c:2715-2738`), and local trace patches
  the function prologue (`jit/x86/beam_asm_module.cpp:157-231`). DREAM's trace
  barrier bumps the epoch (`crates/dreamvm-sched/src/beam.rs:2336-2341`), so
  every cell misses and every activation's next poll interrupts. A miss on a
  traced callee binds `CallOut`, so the call goes through the interpreter's
  trace path. Admission (entry, resume, return-resume and the poll's
  revalidation) refuses native execution while any session has meta patterns,
  a call-count, call-time or call-memory session exists, or the process has
  `TRACE_CALLS` (the current rule, `selected_native_entry.rs:2561-2590`, read
  from one summary word instead of the trace `RwLock`). A refused resume
  materializes and continues interpreted.
- `save_calls` is per process; OTP switches that process to
  `ERTS_SAVE_CALLS_CODE_IX` (`process_main.cpp:289-300`). Admission refuses
  native execution while `save_calls_depth > 0`; setting the flag is a process
  BIF (exit-only) or a signal (ends the slot), and the next admission
  materializes.
- Undefined functions never bind: the cell binds `CallOut`, and the
  interpreter's `call_ext` runs the process's `error_handler` path
  (`erts/emulator/beam/beam_common.c:1294-1340` in OTP) with its own
  reductions.

### 2.4 The runtime helper table

One `extern "C"` table of helper functions, compiled into the runtime and
reached through the runtime context pointer the entry already receives. Text
names helpers by ordinal; it carries no runtime address, so AOT objects and
JIT objects stay VM-neutral and need no relocation into the runtime. The
loader admits exactly two kinds of indirect call target: link-cell entries and
helper-table slots, both loaded from the contexts (section 2.7).

**Bridge.** The runtime context holds a pointer to the slot's
`NativeRunScope`: the process, the S2 `ProcessTermScope` (segment), the lexical
workspace, the term lease, VM identity, the atom table, the BIF table, the
`SlotContinuation`, and the S3 effect interface. Each helper takes it out of a
take-once cell for the duration of the call, so a helper cannot re-enter
generated code or another helper, and puts it back before returning. Every
helper body runs inside `catch_unwind`; a panic becomes an `Incident` status
and the scheduler's existing incident path. No Rust unwind crosses generated
code. This is the bridge ADR 0054 selected for its callout, generalized; it
stays in one audited module beside the entry transmute.

**The S2 storage contract.** Helpers read through the slot's segment
(`segment.term_ref`), construct through its append path and reservation, and
reach the owner mutably only through `owner_mut`, whose guard re-qualifies
geometry. They never open a second segment, never hold a view past their
return, and never enter a future, trap, resource or exit record (N5). Generated
code never dereferences a term word: every heap read is a helper. A collecting
helper is declared in the site descriptor; generated code syncs the
descriptor's live X words to the process X bank before it and reloads them
after, and Y words already live in the segment.

| Ordinal | Helper | Collects | Replaces |
| --- | --- | --- | --- |
| 0 | `BUDGET` (try_continue) | no | Yield exit on a quiet expiry |
| 1 | `REVALIDATE` (epoch moved: admission and observed epoch) | no | Interrupt exit on an unrelated load |
| 2 | `LINK_MISS(site)` | no | host `calls.iter().find` and projections |
| 3 | `GROW_STACK(words)` | no | none (segment growth, `max_heap_size`) |
| 4 | `BIF(site or target, args)` stateless and env BIFs, guard and body forms | no | host loop BIF projections; the ADR 0057 callout was rejected and deleted |
| 5 | `GC_BIF(site, args, live)` | yes | interpreter `gc_bif` |
| 6 | `TEST_HEAP(need, live)` | yes | S2 `test_heap` reservation from native code |
| 7 | `PUT_LIST(h, t)`, `PUT_TUPLE(site)` | no | S2 `try_append_cons`, `try_append_tuple` |
| 8 | `BS_START_MATCH(site)`, `BS_MATCH(site)`, `BS_GET_TAIL(site)` | yes | `try_binary_operation` host reader |
| 9 | `TERM_READ(op, word, arg)`: `get_tuple_element`, `is_tagged_tuple`, `get_list`, `element/2` guard, `get_map_elements`, `has_map_fields` | no | interpreter-only today |

The future table build needs an explicit, audited helper class for each
selected operation. The current `BifEntryView` exposes cost, capability,
visibility and function pointers, but no helper-callability or process-effect
class. In particular, `bif_may_trap == false` does not prove purity. Pure and
environment BIFs may be helper-callable only after their actual function and
argument semantics are qualified. A bounded inline prefix (`length/1` under
the tunable, `erlang:'++'/2` on a short left operand) must refuse before
mutation. Anything that may trap, yield, take a process effect, call a Rustler
NIF or reenter BEAM remains `CallOut`. The current `counters:add/3` projection
is a once-only resource mutation, so a generic stateless helper cannot inherit
it. It requires its own prepared result, exactly-once effect and refusal proof
or stays a callout; the counters projection must reflect that choice. Helpers
reuse the same operation and reduction charge as the interpreter, with no
replay after a committed effect.
`BifRef` indices are stable across capability sets (ADR 0036), so text can name
a BIF by index; the helper dispatches through the executing VM's table, which
answers an absent `dreamvm_test` or `dream_extensions` BIF exactly as the
interpreter does.

A failing BIF with no fail label returns `Raise`: the helper has already
recorded class, reason and the BIF frame the way the interpreter's failure path
does, and generated code exits without re-executing the BIF, so its reduction
is charged once.

Sends, `receive`, map construction (`put_map_*`), funs and `apply` stay
exit-only in S4. No target row needs them in native code (section 2.6), and a
native send needs the S3 quiet-receiver commit with native receivers in its
script differential. The helper table is append-only within an ABI major, so
adding them later is a catalog entry, not a new product.

### 2.5 Per-site facts

Facts that depend only on the source site are constants in text, sealed into
the reconstruction packet: local call and return debits (already,
`integer_body.rs:326-345`), `BifRef` and helper class for `bif` and `gc_bif`,
match command shape, successor and fail offsets, live counts. Facts that depend
on resolution live in the link target and are guarded by its epoch: the
`call_ext` entry debit (heavy BIF export 0, ordinary export authored cost),
callee kind and BIF class. `save_calls` is excluded by admission rather than
guarded per call. The per-call `external_call_entry_cost` and
`ActivatedExecutionModule::site_facts` packing
(`crates/dreamvm-code-server/src/activated_module.rs:98`, `:305-320`) are
deleted. A test configuration re-derives every fact on every call and asserts
equality (section 8.4).

### 2.6 Coverage

Three widenings are required by the targets; nothing else is.

1. **Opaque words.** X and Y slots may hold any `ExecutionWord`. Generated
   code tests immediates inline and passes compound words to helpers. Append
   carries a list accumulator and counters a magic-ref tuple.
2. **External calls.** `call_ext`, `call_ext_only` and `call_ext_last` lower
   to link-cell calls in any admitted body, including inside a recursion SCC.
   The current integer producer already admits recursive non-tail `CallExt`
   through the shared original user-call authority, retaining its bank at qualified warmed
   user-module sites. Direct links and tail-call retention remain later work;
   historical compiler wrappers still reject recursive external calls.
3. **Helper ops.** `bif`, `gc_bif`, `test_heap`, `put_list`, `put_tuple2`,
   `bs_start_match3/4`, `bs_match`, `bs_get_tail`, `get_tuple_element`,
   `is_tagged_tuple`, `get_list`, `get_hd`, `get_tl`, `get_map_elements` and
   `has_map_fields` lower to helpers.

Y frames generalize from one word to the function's `allocate` size, since
records already carry `n`. Not widened: non-SCC local calls (the `lcall` probe,
no basket row), funs and `apply` (the parser's `lists:foldl` over 4,097 parts
per pass is under 2 percent of its 262,144 field steps), try and catch
(no target row), receive. Each is a follow-on with its own measured consumer.

### 2.7 The product

`ExecutionWordNativeAbi40`, artifact discriminant 9, ABI 4.0, replacing
`ExecutionWordIntegerMachineChildAbi21` (discriminant 10) and deleting discriminants 1, 3
and 8. Target unchanged: little-endian x86-64 Linux, System V. Entry
`entry(runtime*, code*, frame*) -> u32` as today
(`crates/dreamvm-jit-cranelift/src/execution_word_lowering/entry_adapter.rs:19-41`).

| Context | Fields after the header |
| --- | --- |
| Runtime | interrupt (epoch) word, helper table, take-once `NativeRunScope` cell |
| Code | link cell array and count, site table (match commands, BIF sites) |
| Frame | process X bank, segment base, capacity, top, record count, Y-word count, link depth, reductions, observed epoch, resume coordinate |

Exits: Return 0, Yield 1, Interrupt 2, Deopt 3, Refused 4, CallOut 5,
LinkedCall 6, Raise 7, Incident 8. Yield now means a real switch: the top
record and live X are already published, so it is O(1). Interrupt means
revalidation refused admission. Deopt converts only the top record to an
interpreter frame. Return pops the run and its marker.

Native entry happens only inside the dispatcher: at a nominated local call, at
the dispatcher's resume of a process whose top is native, and at a return into
a `NativeRun` marker. The activation borrows the dispatcher's lease, segment
and process for the call; there is no separate drive, no lease hand-off and no
re-collection. The new product must prove that every indirect call target
flows from a code-context cell or runtime-context helper slot. Today's
`validate_completed_clif` checks the closed local import graph and the safe
loader checks relocation targets; neither alone proves indirect-target
provenance. The completed-CLIF producer and an independent artifact consumer
must seal that flow before admission. Undefined symbols and foreign
relocations remain rejected.

## 3. Invariants

| # | Invariant | Evidence | Holds today? |
| --- | --- | --- | --- |
| N1 | One slot runs per scheduler thread under one exclusive lease; generated code runs only inside it. | `RunLease` holds `&'store mut ResidentStore` and is `!Send` (S1 I1). Term-control entry already runs in-slot (`run_loop/mod.rs:1096-1150`). | Yes; S4 makes in-slot the only entry. |
| N2 | No machine frame, register value or borrow survives an exit from generated code. | Every exit unwinds to the entry adapter; the segment holds words and coordinates only. | Yes, by publication; S4 keeps it with process-owned records. |
| N3 | At every collection boundary, every live native term is a writable root selected by the exact site inventory and active parent prefix. Uninitialized NonValue Y cells, inactive records and scalar metadata are not roots. | `gc_root_authorities`, the root visitor and its counts agree on the current bank's qualified extent (2.1); mixed extents must add attached banks (2.1.1). | Holds for the active frozen bank; attached banks are next. |
| N4 | A link target is reached only while its view is `Open` or `Closing` and the caller's scheduler has not passed the barrier that retires it. | Retirement waits for every scheduler's slot generation and zero leases (2.3). | Needs the barrier and pinning. |
| N5 | Helpers run under the slot's S2 segment and never retain a view, open a second segment, or enter a future, trap, resource or exit record. | Take-once scope cell; `TermRef` borrows the segment (S2 4.3). | Provided by the existing S2 scope. |
| N6 | Capability presence is decided per VM. | `BifTable::with_capabilities` and stable `BifRef` indices (`crates/dreamvm-bif-erlang/src/dispatch.rs:539`, ADR 0036). | Yes. |
| N7 | Each stack extent has one authority: interpreter frames or process-owned native records. Materialization moves authority one way. | The current bank owns one native top extent; section 2.1.1 adds return-frame-attached mixed extents. | Holds for the current top extent. |
| N8 | In-slot continuation and a real switch perform identical accounting. | The shared real and quiet budget-turn accounting runs in the current Dispatcher. | Yes for Direct; L9 checks it. |
| N9 | A quiet predicate of `true` means every slot-head drain would be a no-op. | The current doorbell and live pending-owner checks cover the ordinary drain sources. | Yes for the accepted Direct cut. |

## 4. Types

These sketches describe only the later ABI 4.0 segment. The next current-ABI
cut in section 2.1.1 keeps typed banks in the existing active and external
attachments. The process owns every bank's term roots; the Task owns the
original continuation, packet and code lease. The doorbell and quiet
accounting are already production consumers, not new types for this series.

```rust
/// The generated frames of one process, in stack order (dreamvm-interp).
pub(crate) struct NativeStack {
    words: Vec<ExecutionWord>,   // records: [header, Y0 .. Yn-1]
    top: usize,
    records: u32,
    y_words: usize,
    links: Vec<NativeLinkPosition>, // scalar join to Task-owned controls
}

struct NativeLinkPosition { record: u32, control: u32 }
```

- The process segment stores only term words and scalar positions. Its
  `NativeRun` markers join exact Task controls; no process type names
  `CodeBindingLease`. The Task control owns the binding lease, original packet
  and any future borrowed-view id or pinned linked-call lease. Each marker is
  retired or materialized with that same control. Deleting
  `parked_native_callers` requires this complete ownership transfer, not the
  current-ABI external-call cut.
- The packet-qualified materializer converts each run, top first, into
  `ReturnFrame`s and `y_stack` words with exact `return_module`, verifying
  every coordinate against the Task control's original packet. It handles
  paid-debit state as today's publication does. The process cannot
  materialize a cross-binding run from a scalar view id alone.
- The native service owns per-view `LinkCell` and immutable target storage.
  The Task control owns unpinned view ids only for a live slot and pins them
  into exact leases before that slot ends. A per-scheduler barrier must delay
  view retirement until all borrowers pass and all leases release.

## 5. Failure modes

| Event | Under S4 |
| --- | --- |
| Purge while a process runs old native code on another scheduler | Close moves views to `Closing` and rings every home. The running slot ends within one budget, pins its links, and its scheduler passes the barrier. The purge system task materializes and scans; a hard purge kills the process; its exit drops the leases; the view retires. No text is unmapped while reachable (N4). |
| Purge of code a process only has parked frames in | The segment's links are pinned; the scan materializes and reports them. Soft purge aborts, hard purge kills, as OTP. |
| Hot code load during a native loop | Epoch bump. The next poll calls `REVALIDATE`, which keeps running if admission still holds; cells miss and rebind to the new export. Local calls stay in the old text. |
| Trace pattern or session change | Epoch bump plus the trace summary word. `REVALIDATE` refuses; the activation exits Interrupt and materializes; the interpreter runs the trace path. Cells on traced callees bind `CallOut`. |
| `erlang:trace/3` on this process (`TRACE_CALLS`) | A signal: the slot ends at the next expiry. Re-entry admission refuses and materializes. |
| `process_info` frame items from another process | Introspection signal ends the slot; the owner materializes and answers as today. Non-frame items do not materialize. |
| `process_info(self(), current_stacktrace)` from native code | `process_info/2` is a process BIF, exit-only: `CallOut`, then the interpreter's BIF materializes. |
| GC from a collecting helper | Roots: interpreter roots, synced X, every segment word (N3). The collector rewrites in place; generated code reloads X. |
| GC requested by another process | Signal, slot end, boundary GC over the same roots. |
| Exception raised by a native op | Guard failure or overflow deopts before the operation (as today). Deopt converts the top record; the interpreter raises; unwinding that reaches a marker materializes; class, reason and stacktrace are the interpreter's. |
| Exception from a helper BIF | `Raise` with the interpreter's failure record; the dispatcher continues exception handling at the site; no re-execution. |
| Exception from an interpreted callee reached by `CallOut` | Unwinding reaches the marker and materializes, then unwinds normally. Native records carry no catch (handlers are not admitted). |
| `error_handler` and undefined functions | Cells never bind them; `CallOut` runs the interpreter's undefined-function path. |
| `exit(Pid, kill)` or a link exit from another scheduler | Staged arrival, doorbell, slot end, ordinary exit. Exit drops the segment and its leases. |
| Helper panic | Contained in the helper; `Incident` exit; the existing scheduler incident path. Generated code never unwinds. |
| Native recursion deeper than the segment capacity | `GROW_STACK` grows the segment and applies the interpreter's stack growth and `max_heap_size` check. A kill happens at the same depth as interpreted recursion. |
| Machine stack depth from cross-binding calls | Bounded by `LINK_DEPTH_MAX`; deeper calls trampoline through the dispatcher's native loop. |
| Offline evacuation or owner transfer | Only of a non-leased resident (S1 I2), so every link is pinned; the segment moves with the body as data. |
| `erlang:hibernate/3` | Drops the segment and its Task-owned controls with the rest of the stack. |
| VM halt | Rings every home doorbell; slots end; exits drop segments; view teardown follows ADR 0050's order after the barrier. |
| A producer forgets to ring | Its drain may be delayed in ordinary slots as well: caught by the existing wake and latency tests, and by the per-producer law (8.3). |

## 6. Interop

| Capability | Verdict | Why |
| --- | --- | --- |
| Same-pid Rust processes, native hosts | Adapt | A nominated host owner service is runnable work and makes the predicate false; host wakers ring the doorbell. The host drive is unchanged. A BEAM child applied from a Rust parent may run native code; the segment lives in the BEAM extent above the Rust parent record, and returning to the parent requires that extent empty, as today. |
| Borrow law | Adapt | Helper views are scoped borrows of the segment (N5); `TermRef` cannot outlive the helper. |
| Fibers, ADR 0033 | Adapt | No generated code runs on a fiber stack: a fiber that applies BEAM parks first and the child runs through ordinary dispatch. Fiber wakers ring the doorbell. The segment has no thread affinity, and fibers are immovable anyway. |
| Typed mailboxes | Unchanged | Receive is not native. |
| Embedding and SDK | Adapt | AOT objects reference helpers and cells only through contexts; the ejected AOT link probe and the feature-skew stage cover ABI 4.0. Two VMs in one process have separate epochs, doorbells, views and cells. |
| `rust/2` doubles, `dream_extensions`, virtual time | Adapt | `BifRef` resolved by the executing VM's table; the timer check reads the installed clock; virtual `advance` rings every doorbell. |
| `dreamvm:spawn_native` | Adapt | Process-effect BIF: exit-only, `CallOut`. |
| Rustler NIFs | Adapt | Exit-only (dirty scheduling, `consume_timeslice`, module-generation lifetime): `CallOut`. |
| Distribution | Unchanged | Remote arrivals stage through the ingress and ring `ARRIVAL`; remote sends are not native. |

Interop checks for the stage are those listed in the
[interop compatibility analysis](structural-change-interop-compatibility.md)
("Interop checks per stage"), plus the latency laws in 8.3.

## 7. ADR effect and deletions

[ADR 0062](../decisions/0062-native-stack-links-and-helpers.md), Proposed:

- supersedes ADR 0053 (the integer product, its "no external imports or helper
  relocations" rule, and its lease consumption per native entry) and ADR 0054
  (scoped term control, ABI 3.0);
- records ADR 0057 as an already rejected and deleted candidate;
- keeps ADRs 0055 and 0056 as rejected records: they are the evidence that a
  shape-specific product keeps the expensive boundary everywhere else;
- amends ADR 0050: link cells are binding consumers; in-slot activations
  borrow binding views and parked Task controls own leases; retirement waits for a
  slot barrier; activation borrows the dispatcher's `RunLease` instead of
  consuming one per entry;
- clarifies ADR 0048 (a native stack segment is the authority for its extent;
  materialization is a one-way transfer, not a shadow), ADR 0051 (the deleted
  fast resume is re-expressed through the lease and the doorbell). The proposed
  helper bridge needs its own ADR 0009 qualification; the current entry
  transmute and ADR 0054's separate term-callout do not grant it.

Proposed deletions at the full ABI 4.0 series tip (source locations at the
frozen baseline):

The current-ABI cut already removes the lease-based Direct integer runner.
The separate non-Direct consumer, parked external callers and canonical
frame publication remain live until their own full producer and consumer
boundaries change.

| What | Where |
| --- | --- |
| Out-of-slot native drive and settlement | `drive_native_local_call` and its outcome mapping (`process_kernel/kernel/drive.rs:33-138`), `settle_restored_native_outcome` (`run_loop/mod.rs:1045`), the `native_step` stash (`:9799-9841`), `pending_native_execution` resume (`:7442-7470`), `InterpError::NativeLocalCallEntryRequested` |
| Parked external callers | `park_external_caller`, `PreparedNativeExternalCaller`, `Task::parked_native_callers` (`task.rs:4487`), `commit_native_external_caller` (`lib.rs:10959`), `restore_native_external_caller` (`lib.rs:12750-12771`, `selected_native_entry.rs:2082`), `ReturnFrame::native_caller` |
| Per-resume re-collection and verification | `loan.frame` resume path, `loan.parent`, `prepare_parent_capacity`, scratch parent banks (`execution_word_invocation.rs:745-915`) |
| Host emulation | `ScalarCalls`, `prepare_scalar_calls`, `scalar_leaf`, Forward and FixedCounter projections (`execution_word_invocation.rs:465-622`, `:966-1058`); the host use of `try_binary_operation` |
| Per-call facts | `external_call_entry_cost` per call (`selected_native_entry.rs:3434-3491`), native `site_facts` packing (`activated_module.rs:98`, `:305-320`) |
| ADR 0054 product | feature `scoped-term-control-jit`; `term_invocation.rs` (346), `term_control.rs` lowering (1,095), `term_entry_adapter.rs` (344), the term text provider, interp `selected_native_term_control.rs` (2,284), statepoint `term_control.rs` (704), `run_dispatcher_with_native_term_entry`'s term arm |
| Residual features and products | `nested-native-callers-consumer` and its bin; `unsafe-jit` legacy inspection forwarding through sched, facade and CLI; `LegacyOwningAbi12`, `ScopedTermControlAbi30`, `ExecutionWordIntegerMachineChildAbi21`; helper catalog v1 (`helper.rs`, replaced by v2) |
| Per-call probing | the native-service cold-entry probe under the VM-wide mutex for sites that have a native state (`native_code_service.rs:2646`); the trace `RwLock` read per nomination |

## 8. Test plan

Each item names what a missed case would look like.

### 8.1 Counter laws (test-observability, real fixtures)

New `crates/dreamvm-sched/tests/native_boundary_laws.rs` over `fib`,
`jit_callext_a`/`jit_callext_b`, `callext_bif_loop`, `subsys_counters`,
`subsys_binparse` and `jit_callext_native_drv`. Counters: records materialized,
slot entries, real and continued switches, native entries and exits by kind,
link misses and binds, helper calls by ordinal, per-site fact derivations,
pins, barrier waits. Laws L1 to L7 tighten in the commit that earns each.
Without them a regression to publication or to the host loop would only show
as a slower row.

### 8.2 Differential (ADR 0008, pinned OTP)

The existing corpus plus new fixtures, compiled with the pinned `erlc` and
added with `git add -f`:

- `native_frames.erl`: deep native recursion observed from another process by
  `process_info(P, [current_function, current_location, current_stacktrace,
  backtrace, stack_size, heap_size, total_heap_size, memory, reductions])`;
  exception at depth with a stacktrace; `catch` in an interpreted caller of a
  native callee.
- `native_reload.erl`: a native loop calling `?MODULE:step/1` and a local
  `step/1` across `code:load_binary`; soft and hard purge while the loop runs
  on another scheduler; `erlang:delete_module/1` and the `error_handler`
  path; an `on_load` module called from native code.
- `native_trace.erl`: `erlang:trace_pattern` global and local, `call_count`,
  `call_time`, `return_trace`, and `erlang:trace(P, true, [call])` set on a
  running native loop from another process; `process_flag(save_calls, N)`
  on self and `process_flag(P, save_calls, N)`.
- `native_limits.erl`: `max_heap_size` kill during deep native recursion;
  `erlang:hibernate/3` from interpreted code above a native run.
- Reductions, yields and `context_switches` for every basket row (L8).

### 8.3 Fairness and latency

A native loop shares a scheduler with, in turn: a BEAM sibling, a fiber, an
Async Rust host, a timer (`send_after` to a waiting process, under the real and
the virtual clock with `dreamvm_test:advance/1`), a remote-node send, a dirty
completion, and a socket delivery. Each must make progress within one budget,
measured in reductions of the loop, not wall time. One law per doorbell
producer: a test that enqueues through that producer while a native loop runs
and asserts the loop's slot ends at the next expiry. The sieve and sibling
latency controls from the plan run unchanged.

### 8.4 Permanent test configurations (test builds only)

Evidence, not products; each runs the differential and the laws' semantic half:

- `native-force-slot-end`: every expiry ends the slot. L9 compares reductions,
  `context_switches` and output with the default.
- `native-force-materialize`: materialize at every slot end (today's
  behavior). Compares every `process_info` item and stacktrace.
- `native-force-cell-miss`: every link cell misses and calls out.
- `native-collect-every-helper`: every collecting helper forces a full
  collection and poisons dead X slots; segment slots above `top` are poisoned.
- `native-fact-recheck`: re-derive every per-site fact and link target on each
  call and assert equality.

### 8.5 Safety

- Miri over the helper bridge: helpers are Rust functions, so Miri calls them
  through the bridge with a Rust-built frame and segment (it cannot run
  generated code). Covers the take-once cell, pointer reconstruction and
  segment indexing.
- Property tests over `NativeStack`: random push, pop, link, pin, materialize,
  collect and drop sequences against a model, asserting N3 and N7 after each
  step.
- Fault: allocation refusal in `GROW_STACK`, `LINK_MISS` and pinning; a panic
  in each helper class; view retirement racing a pin (Loom model in the native
  service: close, ring, pin, slot generation, retire).
- Loader: an object with an indirect call not loaded from a context slot, an
  undefined symbol, or a foreign relocation is refused.

### 8.6 Interop

The stage list from the interop analysis, plus the ejected AOT link probe on
ABI 4.0 and the SDK consumer modes.

## 9. Next implementation boundary and file fence

The next complete consumer is the canonical-state native run below, through
the original gen_server request and ring loop. The published
[scoped transaction](#scoped-transaction-implementation) remains an unpromoted
correctness checkpoint, not the selected execution design. Its one-operation
bridge and repeated fresh entry do not meet ordinary-default performance.

### Canonical-state native run

Select the closed implementation candidate `CanonicalRunAbi36`, persistent
discriminant 12 and exact ABI 3.6. Assign entry, body and helper roles only to
the graph actually emitted. Do not reinterpret ABI 3.5 objects or activate
ABI 4/tag 9. Product, ABI, helper schema, signature, layout and lowering
commitments must match at decoding, binding and invocation; a minimum-version
check alone cannot admit another 3.x provider. Use one direct default-off
backend `canonical-run-jit` feature, with required internal runtime support
forwarding and no facade or CLI runtime selector.

One invocation-local run scope owns the unique Dispatcher capability. A Rust
helper takes it, performs its operation under ordinary typed borrows, and
restores it through an unwind-safe guard before returning to generated code.
A nested machine call receives the same scope. No mutable Dispatcher,
ProcessImpl, register slice, term view or term-scope reborrow survives a helper
or generated child call. Immutable binding metadata and existing observation
atomics may remain borrowed under their exact owners.

Seal source, instruction semantics, initialized roles, frame/handler transfer,
fixed cost and successors from the original IR and exact binding. Narrow
helpers expose one precise semantic operation and permitted state changes;
they cannot call an arbitrary op_* and return generic Continue. Share semantic
leaves with ordinary execution. Generate useful scalar, branch and transfer
work; use safe TERM reads and fitting writes through S2. Runtime operand,
storage, capacity, call-target and observation checks remain. Do not add a
recipe interpreter, generated heap dereference or a helper per individual
register access. This bridge needs its own audited helper and indirect-call
qualification; existing unsafe entry evidence grants no new permission.

Canonical X/Y, IP, reductions and real return/catch frames remain the sole
execution and root authority. Keep restorable Y ceilings, physical root
extent and logical X clobber distinct. Before a helper observation, call or escape, publish completed X/Y writes,
frame and handler geometry, IP/source, reductions, instruction steps and paid
phase. Every original instruction retains its steps, costs, pressure and
preemption checks
and successful postlude. A successful signal-service boundary cannot take the
pre-body refund path. Return restoration precedes its budget and stop checks.

For a linked call, admit bounded machine depth and fallibly reserve the exact
callable/text target and frame capacity before the original debit or commit.
Depth refusal is a before-source fallback. Qualify original call gates and
debit, then commit the real ReturnFrame, module switch, argument prefix and
entry semantics before the machine call.
This is not the integer child's delayed-commit protocol. Synchronous return
consumes that same frame with ordinary restoration and X-clobber ordering.
On escape, propagate status out of all machine frames without popping,
restoring or recommitting canonical frames; the actual child stays current.
Same-function tail recursion uses a direct loop only when both target code
and entry ordinal match. A cross-function tail uses a
`TailReady` target trampoline: qualify capacity and the exact target before
debit, commit the canonical tail and successful postlude once, then return from
the current machine function. The nearest generated non-tail caller reloads
that paired entry, code and ordinal and calls again without repeating its own
call preparation or debit. Only `ReturnRestored` reaches its successor; other
escapes propagate unchanged. The root driver uses the same target loop inside
the existing lexical scope and allowance, without fresh entry nomination or
source requalification. No interpreter operation is emulated by that loop.

The target inherits the outgoing function's waiting-parent witness, including
its absence at root. A tail creates no canonical frame or waiting parent.
Outgoing text stays in bounded custody until machine frames and the lender
end. Reuse an exact retained target before reserving another custody slot,
including when the slot array is full; new capacity refusal precedes debit.
Budget, pressure, observation and postlude stops retain their original
canonical escape; they cannot become `TailReady`. Seal its distinct outcome
and audit the target reload, loop, original debit and return propagation.
Generated caller loops keep synchronous child tails in generated execution.
Root-driver returns and reentries remain explicit native transitions in
measurements. This replaces neither canonical frames nor their root inventory;
no separate NativeStack or tail-cycle policy is selected.

Allocation, collection, effects, suspension, interpreted children and observer
takeover retain their current owners. A collecting request ends every machine
frame and term/register loan before the scheduler visits complete roots.
Canonical caller Y values and current/return/catch code owners survive that
escape. Later ordinary return may use the existing one-shot fresh-entry hint;
it does not retain a native address or a second continuation authority.

An invocation-local eager target is sufficient initially. Local calls retain
the entered generation; external calls resolve current code at their actual
edge. Keep callable authority in real frame owners and native text alive for
active machine return addresses. The unique run scope retains each exact
entered target CodeBindingLease and borrowed parent binding by bounded machine
depth until its matching machine return or all machine frames unwind. Release
text only after leaving it. This holds text, not terms or continuation state;
canonical current, return and catch owners retain callable generations.
No idle strong link cache or permanent cell
retirement protocol is selected. Release callable ownership at the real
return/tail transition; retire text and displaced panic/user owners at their
existing safe postlender boundaries.

The producer and independent completed-object consumer enumerate every call,
including unreachable blocks. Verify approved helper/target provenance, exact
signature, same-target entry/code/view, bounds and initialization, guard
dominance, publication/debit order, allowed effects, normal restoration and
child-escape propagation. Reject unregistered stores, calls and returns.
Producer receipts alone are insufficient.

The file fence joins native-statepoint planning, native-code identity, JIT
lowering and verifier, binding, the FFI scope and narrow interpreter/TERM
seams. Scheduler work uses existing run/terminal owners. Add no scheduler,
mailbox, root inventory, frame stack or binding directory.

Use a real gen_server linked child early: a parent Y term is its sole surviving
reference, the child does tuple/list work, and controls force Minor and a real
slot end. Prove the emitted indirect call with no native exit on synchronous
success; escape preserves roots, exact code ownership, one paid call and no
replay. Then complete original request and ring execution before selection.

Acceptance compares original gen_server and ring CPU/instructions with the
same-source ordinary default, exact output and reductions, plus existing
integer-policy controls. ABI 3.5 improvement alone is diagnostic. If the full
candidate cannot beat ordinary default without ring regression, stop this
native line and advance shared ordinary execution costs. Historical recovery
remains separate. After complete replacement, delete ABI 3.5's operation
pointer/thunk, generic frontier bridge, repeated shape/ordinal qualification
and native-to-native fresh-entry cycle. Retain integer ABI 2.1 and ABI 3.0
until their supported consumers are actually replaced.

The following current-ABI integer boundary remains a separate conditional
design, not a prerequisite for ABI 3.6. The current integer ABI has already
cut over Direct entry, quiet in-slot refill and process-owned typed banks
across real budget yields. Section 2.1.1 defines its retained external-caller boundary. Section 2.1.2 describes the
bounded integer machine-link boundary, reusing its banks and Task controls
rather than requiring a packed stack. Its source fence includes the integer producer,
completed-product verifier/consumer, invocation, interpreter attachment and
return consumers, Task controls, and the joined code-server/native-service
close barrier. The implementation must close that full boundary before entry
is admitted; a ready transfer alone cannot earn the machine-link law.

The broader ABI 4.0, helper catalog and segment representation stay proposed.
Each later complete producer/consumer switch deletes only the actual old
paths it replaces. One persistent schema describes features its real consumer
admits; unused helper slots and parallel production selectors are not a
prelude. The helper bridge separately proves its take-once loan, writable
roots, relocation reload, refusal and panic containment. No performance claim
or architectural acceptance follows from this documentation amendment.

The ABI 3.6 run and separate bounded integer machine-link proposal consume
the existing S1 resident lease and S2 term segment; neither changes those
owners or S3's effect semantics. The bounded integer proposal does not include
a send helper. ABI 3.6 uses the canonical send primitive and its original
paid effect and retirement owners.

## 10. Expected gain

The broader ABI 4.0 expectation is that retained frames, generation-qualified
calls and useful native helpers remove
repeated host projection, publication and collection at real call boundaries.
Their value depends on how much useful work remains native. Measure complete
external-call, append, counter, parser and binary-match commands with exact
output, along with interpreter fallback and mixed Rust/BEAM controls.

Keep generated-body cost separate from boundary cost, startup from repeated
work, and single-home instructions from shared-generation traffic across
schedulers. The selected bounded integer product does not qualify general
term-bearing frames, collection or cross-binding calls. Earlier composed
floor estimates do not establish current performance or original-basket
recovery; use the measured release products and preserved pre-C1/C3 reference.

## Not pursued

- **A frame kind every walker decodes.** Six OTP-format decoders against one
  verified materialization path, for observers that occur zero times per op on
  every row (2.1).
- **Publication at every real slot end.** Keeps O(depth) per real switch, per
  deopt and per call to an interpreted callee (2.1, item 4).
- **Backend stack maps over machine frames.** A machine frame cannot own a
  parked or migrated process; the statepoint design already restricts stack
  maps to transient collecting calls.
- **A lease clone per linked call.** An atomic increment and decrement on a
  shared cache line per call; the slot barrier gives the same guarantee for
  in-slot borrows at zero per-call cost.
- **Per-scheduler dispatch tables.** ADR 0050 deleted them as lifetime
  authorities; cells are per binding view.
- **Per-benchmark projections.** ADRs 0055 to 0057 measured that approach.
  The transaction instead closes the shared client, server and callback
  consumer through source-derived operations.
- **Inline heap reads in generated code.** It would put segment geometry in
  the ABI and add unsafe reads outside ADR 0049's audited module. Every heap
  read is a helper; inlining is reversible layout policy for the continuation
  plan under ADR 0051, with a tournament if a row needs it.
- **Dropping the per-call epoch load.** OTP observes new breakpoints only after
  a code barrier, so DREAM could check the epoch only at budget expiry if
  `erlang:trace_pattern/3` waited for the slot barrier as OTP's does. That
  saves about three instructions per Fib call and changes the trace subsystem;
  it is a follow-on with the Fib body work.
