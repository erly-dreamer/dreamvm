# S4: native frames are real frames, and native code links natively

Status: design for [ADR 0062](../decisions/0062-native-stack-links-and-helpers.md)
(Proposed). Date: 2026-10-18. Owned by the
[performance recovery plan](../plans/otp-performance-gap-closure.md). Builds on
the [S1](s1-run-lease-custody-proof.md), [S2](s2-slot-scoped-storage-access.md)
and [S3](s3-effects-commit-in-place.md) designs and ADRs 0059 to 0061.

## Outcome

Generated code runs inside the dispatcher's slot, under the dispatcher's lease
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

| Law | Today (2026-10-18 tip) | S4 |
| --- | ---: | ---: |
| L1 native parent records published per quiet yield (Fib 32) | 18.6 | 0 |
| L2 scheduler slot round trips per quiet budget yield | 1 | 0 |
| L3 native exits per linked `call_ext` (native or BIF callee) | 1 | 0 |
| L4 scheduler slot transitions per native call to an interpreted callee | 2.15 | 0 |
| L5 parent records re-collected or re-verified per resume | 18.6 | 0 |
| L6 per-site fact derivations per call (`function_at_ip`, `saved_call_dispatch`) | 2 | 0 |
| L7 materializations per real switch of a native process | 18.6 records | 0 |
| L8 reductions, yields and `context_switches` against pinned OTP | equal | equal |
| L9 reductions and `context_switches`, in-slot against forced slot end | n/a | equal |

Targets (instructions:u per op, work only, after the tunables and S1 to S3):
external calls about 700 to under 173 (historical 173), identity append about
700 to about 150 (100), Fib 68 to about 49 (45.3), counters about 1,100 to under
500 (1,087), parser about 744M to about 485M per pass (239.8M; S5 removes most
of the rest). Section 10 derives them.

## Current-ABI production boundary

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
compound values in registers that the code inspects, and every BIF loop
except the default-off ADR 0057 product. The basket rows that matter need only
three widenings (section 2.6).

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

The bounded cut keeps the current `ExecutionWordIntegerAbi20` product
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
External calls still materialize and use the existing parked-caller bridge.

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

### 2.1.1 Later mixed extents and cross-binding calls

The remainder of this subsection describes the later whole-S4 design, not
extra machinery required by the bounded cut above. A `NativeRun` marker,
cross-binding links and borrowed-binding retirement need their own complete
producer and consumer cut. In particular, `CodeBindingLease` is currently
private to the native service: the link-list sketch does not authorize moving
it into the interpreter or duplicating the Task's existing lease.

**Decision.** Native frames are records in a process-owned `NativeStack`
segment, in OTP stack order. Each record is `[header, Y0 .. Yn-1]`. The header
is an immediate-tagged word holding the return coordinate and `n`, so the
collector can never follow it. The current function's Y frame is the top
record; a local call writes the caller's return coordinate into its header and
pushes the callee's record at `allocate`. The interpreter's logical stack
refers to a run of native records through one `ReturnFrame` of kind
`NativeRun`. The collector walks the segment directly. Every other frame
observer calls `ProcessImpl::materialize_native_stack()` first, which converts
the segment into ordinary interpreter frames through the existing publication
code, and then walks as today.

The segment is process data, not machine state. It holds no machine address,
register value or borrow, so it survives a real slot end, a park, a migration
and a resume unchanged. Machine frames still unwind at every exit from
generated code. The process contract's rule that no machine frame crosses a
handoff (interop analysis, capabilities table) is kept, and ADR 0033 needs no
new rule because nothing thread-affine is retained.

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
`NativeRun` marker frame; native code that calls out to interpreted code
leaves its own record on top of the run and pushes a marker. Runs and markers
nest in call order, so the marker being popped always owns the segment's top
run (asserted). A process stack can therefore alternate interpreter and native
extents any number of times, with one authority per extent.

**Bindings.** Records do not name their binding. A small link list records,
for each run and for each cross-binding call inside a run, the record index
where that binding's records start and a `LinkBinding`:
`Unpinned(BindingViewId)` while the slot that created it continues, and
`Pinned(CodeBindingLease)` after a real slot end. Same-binding recursion adds
no link. Pinning is O(unpinned links) at the slot epilogue: one Fib run is one
link. Materialization, purge attribution and return-resume read the link
list, so each materialized `ReturnFrame` gets its exact `return_module` instead
of today's `dispatch_module` attribution (`selected_native_entry.rs:3137`),
which would be wrong once cross-module links exist.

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
drop the segment and its leases without materializing. `garbage_collect`,
`stack_size`, `memory` and heap sizes read the segment without materializing.

### 2.2 In-slot continuation

At budget expiry, both the dispatcher's yield test and generated code's poll
call `SlotContinuation::try_continue(spent)`. If the scheduler has nothing else
to do, it performs the same switch accounting a real switch performs and
returns a fresh budget; execution continues at the same point under the held
lease and the open segment. Otherwise it returns `None` and the caller yields
as today.

**One accounting function, two callers.** Commit 3 first extracts from the
real epilogue and prologue the accounting a yielded-and-repicked process
receives: the reduction fold (`fold_slot_reductions`, `run_loop/mod.rs:5972-5982`:
VM metrics and `process.reductions`), `reset_slot_reductions`, reopening
`SlotReductionAccounting` (`:203-228`), `add_context_switch` (`:6580`), the
logical slot clock increment (`:5589`), the slot-entry one-shots that S2's
`ResidentSlotRequests` clears, the slot-step count, and the `long_schedule`
start time. The real path and the continuation call that one function, so the
two cannot drift. OTP's `erts_schedule` increments `context_switches`
unconditionally when it re-picks the same process
(`erts/emulator/beam/erl_process.c:10178`) and checks timers on the same
occasion (`:9797-9810`), so the counters match by construction (L8, L9).

**The quiet predicate.** `try_continue` returns `None` when any of these holds.
Each item is either a scheduler-local fact or a doorbell bit:

| Condition | Observed through |
| --- | --- |
| Another online-runnable resident, nominated native host owner service, runnable `on_load` terminal effect (`Scheduler::has_runnable_work`, `crates/dreamvm-sched/src/beam.rs:3645`) | run-lane count on the store, read through the held `RunLease` |
| A republished fiber trap, a pending wake nomination, port work, port monitor DOWNs, busy-port suspends, pending owner exits, profile events awaiting delivery | scheduler-local pending bits, set on the owner thread by their producers |
| A staged cross-owner arrival, signal, kill or request for any resident here, including this one (`claim.has_staged_arrival()`, S1) | doorbell `ARRIVAL` |
| A cross-scheduler signal, routed pid signal, dist inbox event, socket delivery, autoload or code operation completion, inet control, trace-delivered start or completion | doorbell bit per channel |
| A due timer or VM clock correction, read through the installed clock so virtual time is honored | local wheel deadline against one clock read |
| A dirty or offloaded completion, a fiber or host waker | doorbell `COMPLETION` |
| Halt, trace lifecycle request, crashdump request, code barrier | doorbell bits rung on every scheduler by the VM-global producer |
| A slot-boundary collection would run (heap pressure, `gc_retry_seat`) | the boundary GC predicate, evaluated as the real path does |
| This process has schedule trace (`running`, `procs`), `system_profile` or `long_schedule` monitoring, or msacc is enabled | flags; the real path emits the events and timings |

**The doorbell.** One `SchedulerDoorbell(AtomicU64)` per scheduler. Every
cross-thread producer sets its bit with a `fetch_or(Release)` after publishing
its payload. The `cross_sched::Channel` sender already keeps an atomic queued
count per send (`crates/dreamvm-resources/src/cross_sched.rs:3927-3940`, `:3949-3966`); it
gains the doorbell and bit at construction, so channel producers need no
per-site edit. The tokio-`Notify` producers (dist inbox, socket delivery,
completion notify, `crates/dreamvm-sched/src/io.rs:121`, `:649`, `:767`) and
the VM-global latches ring next to their existing notify. The virtual clock's
`advance` rings every scheduler, because it can make a timer due without any
message.

The slot head consumes the doorbell (`swap(0, Acquire)`) and runs only the
drains whose bit is set, plus the local ones. That makes the doorbell the
production authority for the real path too: a producer that forgets its bit
loses wakes in ordinary slots, where today's hang and latency tests catch it,
not only under in-slot continuation. It also removes the empty drains from
every real slot.

**Fairness.** Continuation never skips another resident: a runnable sibling
makes the predicate false at the next expiry, exactly when OTP's `schedule()`
would pick it. A cross-thread arrival is noticed at most one budget late, which
is OTP's latency for a running process's signals. Latency laws (section 8.3)
check that a sibling BEAM process, a fiber, an Async Rust host, a timer and a
remote arrival each make progress within one budget of a native loop.

**What continuation is not.** It never runs another process, never releases
the lease, never drains anything, and never changes the yield point: the poll
placement and reduction charges are those that already match OTP's 39,095 Fib
slices (39,092 measured). It replaces the deleted fast resume without a raw
pointer, because the lease already holds the store and the doorbell is a
shared atomic owned by the scheduler.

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
  move. This is OTP's model exactly: JIT code dispatches through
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
view by id (`Unpinned`), with no atomic per call. Retirement is made safe by a
slot barrier, which is OTP's code barrier (`erts_schedule_code_barrier`,
`erts/emulator/beam/beam_bif_load.c:300-320`):

1. Purge, delete or replacement closes the generation's callable admission
   (code server, as today) and moves each service binding view to `Closing`.
   It rings `CODE_BARRIER` on every doorbell.
2. Every scheduler ends its current slot within one budget. Its epilogue pins
   every unpinned link (allowed in `Open` and `Closing`) and publishes its
   slot generation.
3. The view retires (`Retired`, unmap, free targets and cells) only after
   every scheduler's slot generation has advanced past the close and its lease
   count is zero. An idle scheduler counts as passed.

Pinning in `Closing` is not a new admission: it converts a borrow that already
exists into the lease ADR 0050 requires for a parked continuation. The purge
scan then sees the process's frames in the old code, exactly as OTP's
`check_process_code` sees CP words in the old region
(`beam_bif_load.c:1149-1214`), and a hard purge kills the process
(`erts/preloaded/src/erts_code_purger.erl:259-260`) before the lease drops.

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
| 4 | `BIF(site or target, args)` stateless and env BIFs, guard and body forms | no | host loop BIF projections, ADR 0057 prepared effect |
| 5 | `GC_BIF(site, args, live)` | yes | interpreter `gc_bif` |
| 6 | `TEST_HEAP(need, live)` | yes | S2 `test_heap` reservation from native code |
| 7 | `PUT_LIST(h, t)`, `PUT_TUPLE(site)` | no | S2 `try_append_cons`, `try_append_tuple` |
| 8 | `BS_START_MATCH(site)`, `BS_MATCH(site)`, `BS_GET_TAIL(site)` | yes | `try_binary_operation` host reader |
| 9 | `TERM_READ(op, word, arg)`: `get_tuple_element`, `is_tagged_tuple`, `get_list`, `element/2` guard, `get_map_elements`, `has_map_fields` | no | interpreter-only today |

Classification is decided once, at BIF table build, from registration
metadata (the M8a idiom): pure and env BIFs that cannot trap are
helper-callable; a BIF with a bounded inline prefix (`length/1` under the
tunable, `erlang:'++'/2` on a short left operand) is helper-callable when the
helper can refuse before mutation; everything that may trap, yield, take the
process (`wants_process`), produce a process effect (`dreamvm:spawn_native`
among them), call a Rustler NIF, or reenter BEAM is exit-only and binds or
exits `CallOut`. Helpers call the same Rust function the interpreter calls for
the operation, including its reduction charge, so they add and skip nothing.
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
   to link-cell calls in any admitted body, including inside a recursion SCC
   (today a recursion-mode body cannot contain a `CallExt`,
   `crates/dreamvm-test-fixtures/sources/jit_callext_a.erl`).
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
`ExecutionWordIntegerAbi20` (discriminant 2) and deleting discriminants 1, 3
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
re-collection. The loader admits indirect calls whose callee is loaded from a
code-context cell target or a runtime-context helper slot and nothing else, and
keeps rejecting undefined symbols and foreign relocations.

## 3. Invariants

| # | Invariant | Evidence | Holds today? |
| --- | --- | --- | --- |
| N1 | One slot runs per scheduler thread under one exclusive lease; generated code runs only inside it. | `RunLease` holds `&'store mut ResidentStore` and is `!Send` (S1 I1). Term-control entry already runs in-slot (`run_loop/mod.rs:1096-1150`). | Yes; S4 makes in-slot the only entry. |
| N2 | No machine frame, register value or borrow survives an exit from generated code. | Every exit unwinds to the entry adapter; the segment holds words and coordinates only. | Yes, by publication; S4 keeps it with process-owned records. |
| N3 | At every collection boundary, every live native term is a writable root selected by the exact site inventory and active parent prefix. Uninitialized NonValue Y cells, inactive records and scalar metadata are not roots. | `gc_root_authorities`, the root visitor and its counts must agree on the bank's qualified extent (2.1). | Publication supplies interpreter roots today; the bounded cut supplies native roots directly. |
| N4 | A link target is reached only while its view is `Open` or `Closing` and the caller's scheduler has not passed the barrier that retires it. | Retirement waits for every scheduler's slot generation and zero leases (2.3). | Needs the barrier and pinning. |
| N5 | Helpers run under the slot's S2 segment and never retain a view, open a second segment, or enter a future, trap, resource or exit record. | Take-once scope cell; `TermRef` borrows the segment (S2 4.3). | Needs S2 commit 2. |
| N6 | Capability presence is decided per VM. | `BifTable::with_capabilities` and stable `BifRef` indices (`crates/dreamvm-bif-erlang/src/dispatch.rs:539`, ADR 0036). | Yes. |
| N7 | Each stack extent has one authority: interpreter frames or process-owned native records. Materialization moves authority one way. | The bounded cut has one native top extent (2.1); later mixed extents require marker ownership (2.1.1). | New. |
| N8 | In-slot continuation and a real switch perform identical accounting. | One extracted function, two callers (2.2). | New; L9 checks it. |
| N9 | A quiet predicate of `true` means every slot-head drain would be a no-op. | The slot head runs drains by the same doorbell and local bits. | New. |

## 4. Types

These sketches describe the later mixed-extent product. The current-product
cut in section 2.1 retains Task continuation and parked-caller ownership and
does not introduce these markers, links or borrowed binding states.

```rust
/// The generated frames of one process, in stack order (dreamvm-interp).
pub(crate) struct NativeStack {
    words: Vec<ExecutionWord>,   // records: [header, Y0 .. Yn-1]
    top: usize,
    records: u32,
    y_words: usize,
    links: Vec<NativeLink>,      // one per run and per cross-binding call
}

struct NativeLink { record: u32, binding: LinkBinding }

enum LinkBinding {
    /// Borrowed by the running slot; valid until this scheduler's next slot end.
    Unpinned(BindingViewId),
    /// Owned across slots, as ADR 0050 requires for a parked continuation.
    Pinned(CodeBindingLease),
}
```

- `ProcessImpl` gains `native: NativeStack` and `native_top: bool` (the current
  function is the top record). `ReturnFrame` gains a `NativeRun` kind with no
  return IP. `Task::pending_native_execution`, `parked_native_callers` and
  `ReturnFrame::native_caller` are deleted.
- `ProcessImpl::materialize_native_stack(&mut self)` converts every run, top
  first, into `ReturnFrame`s and `y_stack` words with exact `return_module`,
  validating each coordinate against its binding's packet directory
  (`OwnedIntegerRecursionStatepoints::verify_parent_records`,
  `integer_recursion_before_instruction.rs:531-560`, generalized to the
  record schema). It handles the paid-debit state exactly as today's publish
  (`native_instruction_already_paid`, `selected_native_entry.rs:2209`).
- `SlotContinuation` (new file `crates/dreamvm-process/src/slot_continuation.rs`):

  ```rust
  #[doc(hidden)]
  pub trait SlotContinuation {
      /// Account a switch and return a fresh budget, or None to yield.
      fn try_continue(&mut self, spent: u64) -> Option<i32>;
  }
  ```

  sched implements it over the `RunLease` run-lane count, the doorbell, local
  bits, the timer wheel deadline, the installed clock and the extracted switch
  accounting. The dispatcher receives `&mut dyn SlotContinuation` with the rest
  of its slot context, and `NativeRunScope` lends it to `BUDGET`.
- `SchedulerDoorbell` (dreamvm-resources): `ring(bit)`, `take()`,
  `is_quiet()`. `Channel::new` takes `(Arc<SchedulerDoorbell>, bit)`.
- Native service: `BindingViewState { Open, Closing, Retired }`, a per-view
  `Box<[LinkCell]>` in the code context, `LinkTarget` records owned by the
  view, `pin(BindingViewId) -> Result<CodeBindingLease, Retired>`, and a
  per-scheduler `slot_generation: AtomicU64` with an idle flag.

## 5. Failure modes

| Event | Under S4 |
| --- | --- |
| Purge while a process runs old native code on another scheduler | Close moves views to `Closing` and rings `CODE_BARRIER`. The running slot ends within one budget, pins its links, and its scheduler passes the barrier. The purge system task materializes and scans; a hard purge kills the process; its exit drops the leases; the view retires. No text is unmapped while reachable (N4). |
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
| `erlang:hibernate/3` | Drops the segment and its leases with the rest of the stack. |
| VM halt | Halt bit on every doorbell; slots end; exits drop segments; view teardown follows ADR 0050's order after the barrier. |
| A producer forgets its doorbell bit | Its drain is skipped in ordinary slots as well: caught by the existing wake and latency tests, and by the per-producer law (8.3). |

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
  relocations" rule, and its lease consumption per native entry), ADR 0054
  (scoped term control, ABI 3.0) and ADR 0057 (prepared BIF effect loops,
  ABI 2.1);
- keeps ADRs 0055 and 0056 as rejected records: they are the evidence that a
  shape-specific product keeps the expensive boundary everywhere else;
- amends ADR 0050: link cells are binding consumers; in-slot activations
  borrow binding views and parked segments own leases; retirement waits for a
  slot barrier; activation borrows the dispatcher's `RunLease` instead of
  consuming one per entry;
- clarifies ADR 0048 (a native stack segment is the authority for its extent;
  materialization is a one-way transfer, not a shadow), ADR 0051 (the deleted
  fast resume is re-expressed through the lease and the doorbell), and
  ADR 0009 (the entry and helper bridges are one audited module; no new class
  of unsafe).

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
| ADR 0057 product | feature `prepared-effect-loop-jit`; `prepared_effect_loop.rs` (433), `prepared_effect_loop_body.rs` (1,326), invocation `prepared_effect_loop.rs` (628), `prepared_effect_loop_text_provider.rs` (446), its law tests, interp `selected_native_entry.rs` gated section (about 1,470), statepoint `prepared_effect_loop.rs` (1,519), the sched arm |
| Residual features and products | `nested-native-callers-consumer` and its bin; `unsafe-jit` legacy inspection forwarding through sched, facade and CLI; `LegacyOwningAbi12`, `ScopedTermControlAbi30`, `PreparedBifEffectLoopAbi21`, `ExecutionWordIntegerAbi20`; helper catalog v1 (`helper.rs`, replaced by v2) |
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

## 9. Commit plan and file fence

Ordered. Nothing ships before the series ends, so each commit goes directly to
its end state with no inactive precursor, shadow or adapter; intermediate
commits may be red and say so. Commits 3, 4, 6 and 7 run workspace nextest;
the series ends with one `just preflight`.

1. **test(runtime): count the native boundary.** 8.1 counters with laws at
   today's bounds, 8.2 fixtures, 8.3 harness. Files: new sched tests, interp and
   jit test-observability counters, fixture sources and `.beam` files.
   Parallel with S1 to S3.
2. **perf(dreamvm-sched, dreamvm-resources): wake the slot head by doorbell.**
   `SchedulerDoorbell`, `Channel` construction with a bit, the `Notify` and
   VM-global producers, virtual-clock `advance`, and the slot head running
   drains by bit. Production-active at once. Files: `dreamvm-resources`
   `cross_sched.rs`, `dist_inbox.rs`; sched `io.rs`, `environment.rs`,
   `run_loop/mod.rs` slot head (`run_one_slot` head, about `:5451-5760`);
   `dreamvm-timer` `lib.rs` (`advance`, `:1332`); fiber and host waker sites.
   After S2 commit 7 (it edits the trace-retirement check in the same head)
   and S1 commit 4 (host drive lines; S4 edits only the nomination wake).
3. **perf(runtime): continue a quiet interpreter yield in its slot.** Extract
   the switch accounting into one function used by the real epilogue and
   prologue; `SlotContinuation` in dreamvm-process; the dispatcher's yield
   test calls it; `native-force-slot-end`. Laws L2 (interpreted), L8, L9;
   latency laws. Files: process `slot_continuation.rs` (new); sched
   `run_loop/mod.rs` accounting and yield arm; interp `lib.rs` `run_slot`
   yield test only. After S2 commits 5 and 7 (`run_slot` and accounting
   lines).
4. **refactor(runtime)!: native frames live in a process-owned stack
   segment.** The cutover for M6 and M7: `NativeStack`, the `NativeRun`
   marker, materialization and its hooks (introspection, purge scan,
   exception unwind, debugger, hibernate, exit), the segment in
   `gc_root_authorities`, ABI 4.0 with in-slot entry, Y frames in the segment
   and X in the process bank, `BUDGET`, `REVALIDATE`, `GROW_STACK`, exits
   through `CallOut` (every `call_ext` calls out in this commit), Deopt of the
   top record only, pinning at slot end. Deletes the first three rows of the
   section 7 table and `ExecutionWordIntegerAbi20`. Laws L1, L2, L4, L5, L7;
   `native-force-materialize`, `native-collect-every-helper`. Files:
   jit-cranelift `**`, native-statepoint `**`, native-code `**`; interp
   `selected_native_*`, `lib.rs` (`ReturnFrame`, `gc_root_authorities`,
   return into a marker, native entry sites, exception unwind),
   `error.rs` (one variant deleted), `resident/introspect.rs`,
   `intercept/service_intercepts.rs` (`scan_process_code`); sched `task.rs`,
   `process_kernel/kernel/drive.rs`, `selected_native_execution.rs`,
   `run_loop/mod.rs` native arms (`:1045`, `:1096-1150`, `:7442-7535`,
   `:9799-9841`, `:11675-11697`). After S1 commit 7, S2 commit 2, S3 commits 2
   and 5 (`error.rs`, `task.rs`), and commit 3.
5. **feat(runtime): reach BIFs, matching and construction through helpers.**
   Helper table v2 ordinals 4 to 9, `Raise` and `Incident`, opaque words in
   banks, BIF classes at table build, coverage items 2.6 (1) and (3). Deletes
   the host emulation row. Laws L3 for BIF calls and matches; parser per-field
   counters. Files: as commit 4, plus bif-erlang `dispatch.rs` (class at table
   build), `canonical_bifs.rs` and saved-call dispatch; term and gc only
   through S2's public segment, append and reservation APIs. After S2 commit 4.
6. **feat(runtime): link native call sites through epoch-validated cells.**
   Cells, targets, `LINK_MISS`, `LinkedCall`, `Closing`, the slot barrier,
   coverage item 2.6 (2). Deletes the per-call facts and per-call probing rows.
   Laws L3, L6; `native-force-cell-miss`, `native-fact-recheck`; reload,
   purge, trace and `error_handler` differentials. Files: jit-cranelift
   `native_code_service.rs`; code-server `activated_module.rs`,
   `registry_native_binding.rs`; interp `lib.rs` (`resolve_direct_mfa_target`
   reuse only); sched barrier participation in the slot epilogue. After S2
   commit 7 (cold-entry observation in `native_code_service.rs`).
7. **refactor(runtime): delete the shape-specific native products.** The ADR
   0054 and 0057 rows, residual features and products, helper catalog v1.
   Regenerate `surface-inventory`; update the feature-skew stage and the
   ejected AOT link probe. Files: Cargo features in jit-cranelift, interp,
   sched, facade and CLI; xtask.
8. **docs: accept ADR 0062.** ADR statuses (0053, 0054, 0057 superseded; 0050,
   0048, 0051 status lines; decisions README), the
   [native statepoint design](native/native-statepoint-kernel.md), the
   [native execution contract](native/native-execution-contract.md), crate
   scope docs (jit-cranelift, native-statepoint, native-code, interp, sched,
   process), `docs/crates/dreamvm-sched.md` slot loop section, and a perf run
   record with the section 10 rows measured.

**Fence against S1.** S4 does not edit S1's lease, peer, acquisition, close,
migration or binding code. It reads the run-lane count through the lease
(commit 3) after S1 commit 4, and adds the host nomination wake (commit 2)
after S1 commit 4. Its `lib.rs` edits avoid S1's six call sites.

**Fence against S2.** S4 consumes the segment, append, reservation and
obligations APIs and edits none of their internals. Commit 2 follows S2
commit 7 in the slot head; commit 3 follows S2 commits 5 and 7; commit 5
follows S2 commit 4; commit 6 follows S2 commit 7 in `native_code_service.rs`.

**Fence against S3.** S4 does not edit `process_kernel/active_scope/*`,
`direct_copy.rs`, `dreamvm-alloc`, or the run loop's effect arms
(`:7440-7530`, `:7793`, `:8616`, `:9041`). Commit 4 follows S3 commits 2
(`error.rs`) and 5 (`task.rs`). The native send helper is not in S4; when a row
needs it, it calls S3's `DispatcherEffects`.

**Fence against S5.** S5b's preserving collection walks the segment through
the root inventory API commit 4 adds; S5 edits no native stack code, and S4
edits no collection code.

## 10. Expected gain

Instructions:u per op, work only. "After S3" is the plan's projection
(tunables, S1, S2, S3). S4 removes the M6, M7 and M8 rows and the M8a
remainder from the attribution matrix, plus the parts of "BIF boundary" and
"call, export, module snapshot" that the host loop executes; the floor column
is the mechanism estimate of what remains. Estimates, not measurements;
commit 8 replaces them.

| Row | base | after S3 | S4 removes | S4 floor estimate | ratio after S3 | ratio after S4 |
| --- | ---: | ---: | --- | ---: | ---: | ---: |
| External calls, per call | 173 | about 700 | host loop 357, M8a rest, M7 34, M6, BIF and export share | 60 to 180 (loop, cell call, native `add/2`) | 4.05 | 0.35 to 1.05 |
| Identity append, per call | 100 | about 700 | host loop 533, M7 28, M8a rest | 130 to 180 (loop, `BIF` helper, `'++'` work) | 6.98 | 1.3 to 1.8 |
| Fib 37, per call | 45.3 | about 68 | M7 10, M6 3, slot share 28 percent of the gap | 49 to 50 (the native body) | 1.51 | 1.08 to 1.10 |
| Counters, per add | 1,087 | about 1,100 | host loop 608, M8a rest | 250 to 500 (loop, `BIF` helper, counter update) | 1.01 | 0.23 to 0.47 |
| Parser, per pass | 239.8M | about 744M | M8 251M, M7 30M, M6 7M at 90 percent | about 485M | 3.10 | 2.0 |
| Ring, gen_server, selective receive | | | slot ends are real switches | unchanged | 1.79, 2.02, 1.42 | about the same |
| ETF, per iteration | 26.0M | about 305M | M6 2.1M (single-process yields) | about 303M | 11.7 | 11.7 |
| Boot | 90.2M | about 515M | quiet yields during boot are rare | small | 5.71 | about 5.7 |

Notes:

- Fib's floor is the generated body, 49 instructions per call against 42 at
  equal cycles (the attribution's "native code itself"). Its cycle ratio after
  S4 is therefore close to 1.0; reaching 1.0 in instructions needs the body to
  shrink, which is lowering work, not boundary work. Whole-command Fib also
  needs the boot track.
- The external-call and counter floors are below the historical cost because
  the tip's native integer code and its refcount-free BIF path are already
  cheaper than the historical shims; the laws, not these floors, are the gate.
- The parser's remaining gap after S4 is `binary:split` and `binary:matches`
  continuations and residual storage reads, which S5 owns.
- Cycles should improve more than instructions on external calls and append:
  the host loop's cycle share (42 and 34 percent of the external-call gap) is
  mostly cache traffic from re-encoding and verification.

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
- **Shape-specific products.** ADRs 0055 to 0057 measured that approach.
- **Inline heap reads in generated code.** It would put segment geometry in
  the ABI and add unsafe reads outside ADR 0049's audited module. Every heap
  read is a helper; inlining is reversible layout policy for the continuation
  plan under ADR 0051, with a tournament if a row needs it.
- **Dropping the per-call epoch load.** OTP observes new breakpoints only after
  a code barrier, so DREAM could check the epoch only at budget expiry if
  `erlang:trace_pattern/3` waited for the slot barrier as OTP's does. That
  saves about three instructions per Fib call and changes the trace subsystem;
  it is a follow-on with the Fib body work.
- **Native sends, funs, try and catch, non-SCC local calls.** No target row
  needs them in native code (2.6); each needs its own consumer.
