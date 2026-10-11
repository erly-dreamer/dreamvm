# Mixed scalar loop experiment

Status: design discovery only. No executable experiment is selected.
Documentation effect: maintainer performance research.

## Candidate shape

The smallest useful subject is the existing
[`callext_bif_loop:run/2` fixture](../../crates/dreamvm-test-fixtures/sources/callext_bif_loop.erl).
Keep its Small counter in generated SSA and its compound accumulator only in
the original canonical X/Y banks. Reuse the existing integer arithmetic and
comparison emitters in
[`integer_body.rs`](../../crates/dreamvm-jit-cranelift/src/execution_word_lowering/integer_body.rs),
which currently assume scalar X0, X1 and Y0. Do not carry a term word in
generated registers or add an opcode family. Prove scalar initialization,
liveness and same-function tail transfer with the existing
[`IntegerRecursionInitialization`](../../crates/dreamvm-native-statepoint/src/integer_recursion_initialization.rs)
and the lowered [`call_last` provenance law](../../crates/dreamvm-ir/tests/lower_tests.rs).
The scalar's canonical destination is source-specific: it begins in X0, uses
Y0 only after the original Allocate/Move setup proves that slot live, and is
in X0 again at the tail-call boundary after Deallocate. At CallExt, preserve
the compound accumulator in X0 and publish the Small in its proven Y0 slot;
at CallOnly, preserve the compound accumulator in X1 and publish the Small
in X0. Never flush SSA to a fixed register across all exits.

Allocate, Move, Deallocate, CallExt, CallOnly and Return stay as separate
operations through their existing original-owner paths. In particular,
CallExt and the adjacent CallOnly are not one atomic operation. Before each
callback or exit, generated code would publish the exact source and only the
scalar locations live there. It could reload only after a successful
same-owner completion.
Pending, handoff, deopt, yield and interrupt outcomes must leave through the
existing one-shot custody without executing the generated suffix.

## Maintained counter loop

The maintained `counters_add` row reaches `subsys_counters:add_loop/2` in the
committed real fixture. Its body allocates two Y slots, keeps the Small count
in Y0 and the magic counter reference in Y1, calls `counters:add/3`, computes
the decremented count in X1, restores the reference to X0, then deallocates and
self-tail-calls. The integer path cannot carry the Ref, while the current term
plan rejects a
two-slot frame. The window above is based on `callext_bif_loop`; it leaves
Allocate, Move, Deallocate and CallOnly as separate callbacks, so it does not
cover this loop.

A counter window would keep Y1 and the effect in the original owner, with an
original callback for every `CallExt`. The current term API also calls back
for `CallOnly`, but this is not a semantic requirement. Integer lowering
already emits a charged, polled same-entry self-tail backedge. Folding that
edge here requires equivalent trace/intercept refusal and live epoch checks,
plus the counter loop's exact two-slot frame and root publication proof.
It needs a new private source-span receipt for the paid phase and exact frame
and scalar publication at stops and callbacks. The original Dispatcher still
performs every counter effect and postlude with canonical GC roots. Existing
term-invocation and native-service test observations can qualify generated
activity. The deleted ABI 3.1 candidate's activity on the full maintained row
remains unknown.

The previously missing live trace-route publications now advance the existing
code-load epoch after publishing their selected-target rows; trace-pattern and
profile publication already use that epoch. A generated loop can observe the
same atomic at each original source poll. This closes the known route-coverage
gap, but does not by itself qualify a general CallOnly replacement: the
counter-specific plan must still prove the exact same-entry target and rule
out the code-query, runtime-debugger and local-BIF intercepts. It must also
preserve the CallOnly source and paid phase on an epoch stop. A scalar
decrement and Move span alone would retain most of the loop boundary graph and
does not establish whole-loop profitability.

Any changed helper graph or scalar publication context needs a distinct
private product identity and loader receipts. ABI 3.0 commits to per-site
thunks and does not define scalar-frame publication. ABI 3.1 was rejected and
cannot be reused. This note selects no ABI shape or key encoding.

## Candidate: a source-owned scalar window

The absence of a window API is an interface gap, not yet a semantic blocker.
The existing [`NativeTermControlInvocationScope`](../../crates/dreamvm-interp/src/selected_native_term_control.rs)
already holds the sole original loan, selected `LatencyPolicy`, invocation
step count and original code epoch. A private window method on that scope
could lend a snapshot plus the exact source plan to one generated scalar
region. This adds no term bank, owner, counter authority or atomic.

At entry, the lender would validate the exact plan, owner generation and
current source, then capture original `fcalls`, steps, young allocation
pressure and a non-consuming read-only view of resident one-shot controls.
Sampling must never call `take_pending_self_*`; those methods consume the
original owner's obligation. The generated body keeps only local SSA values
for the proven Small and local reduction/step counters. Before each executed
source it applies the sealed debit with the interpreter's saturating
subtraction, increments steps (including admitted zero-cost direct markers),
and polls in the existing order: `LatencyPolicy` yield (`fcalls <= 0`),
`SLOT_STEP_CAP`, sampled young pressure, then the existing epoch atomic with
Acquire ordering when that source requires a poll. The epoch comparison stays
live at every required site. No operation helper runs per scalar source.

Exclude `DebugLine` and `FuncInfo` from generated execution. Preserve the
original label/debugger-entry refusal: a label with a pending debugger entry
returns to its original owner before effects. Direct-marker steps still count
and their exact zero debit remains distinguishable from an unpaid callback.

The pressure sample is valid only for a closed, allocation-free region with
no Rust helper and no stack-shape change. `young_alloc_pressure()` reads a
thread-local `Cell<bool>`; its setters are slot/GC setup, capacity requests
and stack occupancy changes. A region excluding those actions cannot change
it. The self-GC, self-system-task and self-signal-drain controls are plain
bools in the currently leased resident body. Their producers are owner-side
effect/service paths, not concurrent writers. Each preceding canonical
effect runs `finish_successful_instruction_postlude` before generated code
continues. The window can require these controls clear at entry and rely on
their stability until it returns to an owner boundary. A non-consuming view
must be added to the existing owner if one is not available; do not change
postlude consumption. Recapture pressure and service state only after a
canonical callback has completed successfully on the same owner and exact
continuation. Pending, handoff, deopt, yield or owner/source change ends the
generated suffix immediately.

At a pre-instruction stop, branch out, canonical callback or normal exit,
generated code returns one receipt: sealed source ordinal, outcome,
remaining reductions and steps, and the exact paid phase. A stop before an
executed source is paid with its debit, including `Some(0)` for a zero-cost
direct marker. An original callback entry is explicitly unpaid and leaves
the debit to its canonical owner. The original lender validates the receipt
against the sealed plan and invocation identity, then publishes `process.ip`,
`process.fcalls` and the original holder's source/resume/paid fields once. A
budget or epoch stop before a source preserves the exact debit and
before-instruction resume used by
[`charge_and_poll_term_site`](../../crates/dreamvm-interp/src/selected_native_term_control.rs).
A completed branch carries its original successor and clears the paid phase
only after that successor commits. A callback source is left to its existing
canonical path to charge and execute.

At a canonical callback, the boundary protocol carries only the scalar
payload and source-proven register role when that original instruction needs
it. The lender packs or reads the Small through the canonical process API,
and returns the post-callback scalar only after successful same-owner
completion. No raw term word or register pointer crosses the native ABI. The
callback remains one per original effect/frame operation; the scalar sources
inside each admitted segment do not invoke it.

The process IP need not be written after every pure source if the generated
window has no callback, scheduler re-entry or other observer: its sealed
ordinal is the running PC, and every escaping receipt is validated and
published by the original loan. A code-load change remains visible through
the retained epoch atomic. The bridge must prove there is no same-thread
observer or hidden control producer inside the admitted window. Any source
that re-enters Rust, allocates, changes stack occupancy, mutates a resident
one-shot or observes canonical IP is ineligible.

The original `dispatch_native_term_operation` remains responsible for
Allocate, Move, Deallocate, CallExt, CallOnly and Return. CallExt and CallOnly
remain distinct. The loop's `GcBif2 erlang:'-'/2` may use the existing Small
arithmetic emitter only after a runtime Small check and a proven
non-overflowing fast path. Otherwise it exits to the original `GcBif2`
source before the BIF effect, preserving big-integer, exception and Pending
behavior. At each callback, exit or stop, publish only the scalar location
the exact source proves live and preserve every other canonical root, notably
the X0 accumulator at CallExt. Reload and validate the scalar only after
successful same-owner completion. The source proof must establish each
location's initialization and liveness; Y0 is not live before its original
setup or after Deallocate. Never continue generated execution after Pending
or an effect handoff.

This needs a distinct private product/key/layout receipt and independent
emitted-activity proof. ABI 3.0 commits to one thunk per operation site and
has no scalar-frame receipt. Rejected ABI 3.1 is not reusable. Keep the
experiment behind the existing direct default-off feature and retain the
selected original lender, heap, roots, scheduler and epoch owners. This note
selects no ABI fields and authorizes no unsafe bridge.

## Reopening evidence

No product is selected yet. The whole-row regressions do not attribute cost
to helper crossings, and the current frame, Move, CallExt and tail-call
callback graph remains. Publishing and reloading the scalar at every callback
could add work. First obtain matched current-source attribution for those
boundaries. If it supports an experiment, start with one allocation-free
scalar window that ends before its first canonical frame/effect callback;
do not mirror the counter through all callbacks. This is a bounded probe, not
a complete-loop performance claim.

The existing three-iteration law for `callext_bif_loop` proves result, exact
CallExt debits and guard-failure handoff. It does not prove generated activity
on the maintained row, a stop after a charged CallExt before CallOnly without
effect replay, Pending settlement, dynamic trace/intercept/epoch gates, or
movement of the canonical X0/X1 accumulator across collection and resume.
If the private experiment opens, add only these missing laws to this real
fixture. Y0 is Small where live; this scope needs no compound-Y case. Require
an independent emitted receipt/source join, exact reductions and
after-effect PC, at least 20% paired CPU improvement, and no regression on
affected controls. Stop on the first failed law or gate. The prior 3.25x and
3.11x whole-row regressions do not attribute cost to helper crossings.
