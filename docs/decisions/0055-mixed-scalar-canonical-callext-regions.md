# 0055: Select mixed scalar and canonical CallExt regions

Status: Rejected (slower on the complete counter row); implementation deleted
Date: 2026-10-12

The rejected experiment amends ADR 0054 with a distinct default-off product
contract. Its specification below preserves the decision and stop condition;
it grants no production activation or reusable execution authority.

## Rejection

The unchanged real counter wrapper qualifies generated entry, cold nomination,
canonical frames, exact effects and budget retirement. The full counter
release screen nevertheless increases four-scheduler whole-command CPU time
from 21.54 to 33.29 seconds, a 54.52 percent regression. Qualification stops.
ABI 3.3, its producer, source plan, runtime scopes and admission surface are
deleted. Keep the separately qualified callback-scoped reader loan.

The candidate also enables the older ABI 3.0 experiment, so the comparison
does not isolate ABI 3.3. The single attribution profile does show mixed
helper activity. The emitter retains canonical callbacks for scalar decrement,
frame operations and the tail edge, in addition to CallExt, while callback
projection repeats qualification of initialized compound registers. A fresh
proposal must address the complete operation boundary before another coverage
extension. Neither the passing law nor deletion establishes performance
recovery. The [failed screen](../perf/runs/c1-c3-broader-runtime-2026-10-11.md#mixed-counter-loop-first-cpu-screen-2026-10-12)
retains the comparison and attribution limits.

## Context

The current scoped term-control product enters generated code for admitted
term operations, but each operation returns through a local thunk and the
runtime helper. The retained `callext_bif_loop:run/2` plan contains scalar
guard and decrement work, a compound accumulator in canonical registers, a
CallExt to `erlang:'++'/2`, and a same-function tail edge. The maintained
counter loop has the same mixed shape and an observable `counters:add/3`
effect. Existing short-loop laws prove basic results and debit counts, not
full generated activity, frame/root transitions across collection, or
one-shot handoff. Existing whole-row regressions do not attribute cost to a
particular helper boundary.

The current stateless BIF path creates one `BifArgs` value for cost and body,
but its term backend opens the process term reader for each argument read.
`stateless_vacant` already owns reusable allocation-only call storage for the
inline path. The proposal must reuse that storage and must not add another
owner ledger or claim that its allocations disappear.

ADR 0054's ABI 3.1 and 3.2 experiments are rejected and deleted. This is a
fresh proposal, not a continuation of either product. The failed ABI 3.2
`Move X1 -> Y0` law remains a specific warning that physical frame
publication must be proved before any BIF effect.

## Decision

### Product and region

Select a distinct source-derived product with ABI 3.3, artifact
discriminator 6, and new definition roles 15 through 17 for entry, body and
CallExt thunk. Keep ABI 3.0, integer
ABI 2.0, and rejected discriminators 4 and 5 unchanged. Keep the new product
behind the existing direct, default-off JIT feature. It uses the existing
VM-local native service, activated generation and production RunLease.

The producer admits a closed generic region from original validated source.
It may keep only proven `Small` scalar values in generated SSA. Compound
values stay in the original canonical X and Y registers and frame. The
generated body may perform source-qualified Small arithmetic and comparisons
and take the exact sealed CFG edges. Before any unsupported type, checked
arithmetic overflow, or unsupported operation, it stores the scalar state
and exits at that exact unpaid source for the ordinary interpreter. It does
not decode or construct ExecutionWords.

The admitted loop shape is determined by validated source and statepoint
proofs, not a module name, function name or fixture-specific executor.

Original `Allocate`, `Move`, `Deallocate`, `CallExt`, `CallOnly` and Return
effects use the original canonical owner and physical frame. The source plan
binds initialization, X/Y coordinates, frame transitions and the one exact
same-function backedge. Scalar SSA is synchronized to the original canonical
slot before a callback or exit, and is reloaded only after a validated
completed successor. The original Y stack remains the only Y root inventory.

Entry admits only the source plan's exact entry and activated generation under
the original RunLease. A typed lender read initializes each SSA Small from its
proven canonical source locus. It never passes a process or register pointer
to generated code. An Allocate or Deallocate and any term Move that is not a
proven SSA alias executes the exact source through a sealed site thunk. The
thunk checks source ordinal, current IP, debit phase and expected pre-frame,
invokes the existing canonical operation, then checks the exact successor
and post-frame extent and initialization. The frame join checks both the
relative Y-top watermark and the source-defined stack-word delta. The adapter
captures `base_y_top` and `base_stack_words` at admission. Under the current
single-frame plan, `NoFrame` requires those baselines and `Open { slots: n }`
requires checked `base_y_top + n` and `base_stack_words + n + 1`. Canonical
Allocate performs its original reservation and Nil initialization; canonical
Deallocate performs the original scrub and watermark restoration. In
particular, a Move from X1 to Y0 can proceed only after the canonical Allocate
has established and initialized Y0; generated code never infers a Y base or
indexes a frame that is not yet present.

Before CallExt, and before any pressure check or source operation that may
collect, hand off or leave the region, every live SSA Small is written back to
its exact original X/Y slot. The original dispatcher and collector therefore
observe the complete canonical root inventory. Budget, yield, epoch and
deopt exits publish the same live scalar state before returning to ordinary
execution. An unsupported operation or arithmetic overflow exits at its
exact unpaid source before partially applying that operation. After a
canonical callback, the source plan invalidates or reloads values affected by
the call. No mid-invocation SSA state resumes after a non-Completed result.

### CallExt and BIF lifetime

Every dynamic CallExt passes through the original Dispatcher. Its MFA and
generation checks, trace and breakpoint/intercept ordering, source debit,
selected target, and post-call owner/successor checks remain authoritative.
The generated region cannot call a BIF by name or bypass this route.

For an eligible selected stateless BIF, a generic immutable argument-reader
loan may span that call's canonical `BifCostFn` and selected BIF body. It reads
the original live X argument slice through the current process term owner;
it does not copy words, retain TermRefs, or outlive the callback. Drop it as
soon as the staged callback result returns, before outcome settlement,
result installation, full dispatch postlude, collection or handoff. Keep
CallExt preflight outside the loan. Reuse `stateless_vacant` and the existing
inline owner and cleanup path. The reader does not add a second owner or
change BIF cost, effects, pins, traps, exception behavior or result rules.

The loop may take its backedge only after the canonical CallExt reports the
exact sealed completed successor, the original owner and generation remain
valid, and all scalar and physical register state is synchronized. Pending,
yield, trace/intercept, signal, epoch change, terminal result or owner change
ends this generated invocation. Once the BIF body has run, no refusal or
settlement error may retry the BIF through the interpreter. Unsupported
operations must refuse before effects; after an effect, preserve and finish
the original outcome exactly once.

Every source keeps its original debit, required poll, slot-step bound,
latency policy, allocation-pressure check and Acquire epoch observation.
Initialize the step counter from the original dispatch request's
`slot_steps`. Advance it exactly once for every original instruction attempt,
including zero-cost sources and the self-tail edge; canonical site helpers
must not charge the same attempt again. Check the original bound at the same
source point as dispatch. Each exit records whether that exact source debit
has already been paid, so ordinary continuation cannot charge it twice. No
source effect runs before its required poll succeeds. Update the existing
borrowed Dispatcher step count before every outcome that continues ordinary
execution or hands off to scheduler settlement. A private native count is
not a second authority and cannot replace that publication. Preserve the
canonical postlude at effect-capable CallExt and CallOnly boundaries.
CallExt cost and BIF
proportional work are charged once. A canonical allocation or collection
boundary sees the complete original X/Y roots and frame. No raw term word,
register pointer, or alternate root bank crosses the generated ABI.

### Qualification and stop condition

Use the existing real `callext_bif_loop` and `subsys_counters` fixtures,
existing pinned-OTP oracles, and maintained full-row benchmark harnesses. The
first runtime law must prove actual generated activity, a physical Y-frame
transition with a live compound X root, an exact completed backedge, and a
once-only pending or handoff path. Reuse existing exception, yield, trace,
epoch and moving-collection laws where they cover unchanged behavior. Do not
add a fixture-specific executor or a new test framework.

Compare the complete maintained counter and append rows on the same host
against the current interpreter and retained pre-arc reference. Require a
paired CPU improvement on the target rows that pays for the added code, with
no affected regression. Stop on the first failed semantic law or a slower
result. No
performance result is inferred from ABI 3.1, ABI 3.2, the short-loop law, or
the ABI design.

## Consequences

This contract combines source-derived scalar control with the canonical
CallExt lifecycle and a callback-scoped argument reader. It does not replace
the interpreter, BIF table, heap owner, root inventory, dispatcher, or
settlement path. Invocation qualification requires a new source-plan and object contract,
actual physical frame/root proof, and complete same-host CPU evidence. If the
reader lifetime cannot be implemented without retaining a term borrow into
settlement or mutation, revisit that part of the contract rather than copy
arguments into a parallel owner.
