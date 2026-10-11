# Mixed scalar loop experiment

Status: bounded private product experiment selected; implementation and
performance qualification remain pending.
Documentation effect: maintainer performance research.

## Product boundary

The subject is the maintained real `subsys_counters:add_loop/2` fixture and
the complete `counters_add` performance row. The accepted experiment uses a
new private `ScopedCounterLoopAbi32` product with native ABI 3.2, its own
persistent artifact discriminator and key branch, exact provider-layout
fingerprint, source plan, manifest roles 12 through 14, entry, body, thunk,
and runtime receipt. It stays behind the existing direct default-off
`scoped-term-control-jit` feature. The ABI 3.0 product, its key, source plan,
manifest, and invocation path remain unchanged. The rejected ABI 3.1 identity
and discriminator 4 remain unavailable; the new identity uses discriminator
5.

Do not widen or reuse `TermControlPlan`. Its current source contract admits at
most one Y slot and invokes the original dispatcher for `CallOnly`. The new
`CounterLoopPlan` is a separate source-derived owner for this exact shape. It
binds the complete reachable function IR, source ordinals, original debit and
poll obligations, exact same-entry target, and the two-slot frame proof. It
proves where the Small count and magic counter reference are initialized and
live: the Small is Y0, the reference is Y1, and every CallExt keeps its exact
original X roots, including X0. The plan grants no term ownership, alternate
counter authority, or runtime frame permission.

The rejected ABI 3.1 full-row run improved paired CPU by about 2.2 percent and
increased retired instructions by 7.8 percent; generated activity on that
complete row was not proved. The earlier scalar-only window would also retain
the frame-operation and CallOnly crossings. ABI 3.2 tests a distinct
hypothesis: generate the complete closed source span between canonical
counter callbacks, with full-row activity as an opening condition.

## Closed loop shape

The candidate accepts only a positive Small count before effects. Unsupported
input, an active call-trace route, debugger entry, local BIF intercept, code
query, or any mismatch in the exact loaded source and target stays on ordinary
bytecode. The reference remains in the original canonical process roots; it
does not cross the native ABI or become a generated term value.

The original `Allocate 2` must complete through the canonical dispatcher
before the generated window opens. Inside the window, generated SSA executes
the source-bound moves and setup, the checked Small decrement, frame close and
same-entry tail transfer, and the next iteration setup. It accounts for every
original source debit and step and performs the original latency, step-cap,
young-pressure, and code-epoch polls. These sources do not make per-opcode
interpreter receipt calls. The two-slot backing may remain reserved across
virtual close and re-open only while the exact closed window is active and no
observer can see its physical shape.

Each original `counters:add/3` `CallExt` makes exactly one original-lender
callback. Before the callback, publish that source's exact canonical X and Y
roots, open-two-slot frame, `y_top`, `stack_words`, and `lastGcLiveHint`. The
existing Dispatcher performs the call, BIF, GC roots, and postlude. Continue
the generated suffix only after successful same-owner completion at the exact
sealed successor. Pending, effect handoff, deopt, yield, epoch change, or error
ends the suffix without replaying the effect.

Before admission, capture the selected trace-pattern generation while holding
the original trace registry read guard, then drop the guard before generated
execution. The generated same-entry tail edge Acquire-loads that generation
before bypassing `op_call_only`'s trace and intercept gates. A mismatch exits
with the exact original CallOnly source and paid phase for canonical
dispatch. Existing code-load epoch checks remain separate and run at every
source that requires an epoch poll.

The source receipt identifies the sealed ordinal, outcome, remaining
reductions, executed step count, and exact paid phase. At every stop and
CallExt boundary, the original lender materializes the source-specific
`Open2` or `NoFrame` state, canonical roots, `y_top`, `stack_words`, and
`lastGcLiveHint`. A Small scalar may cross the private helper ABI as an
integer, but a term word, reference, register pointer, or independent root
inventory may not. Materialization follows the source proof for X1, Y0, and
Y1 liveness; it never writes Y0 before Allocate or after a logical Deallocate.

## Qualification and stop rule

The first implementation slice must close the complete producer and consumer:
product and key identity, exact source plan, closed object and loader join,
scheduled invocation under the original RunLease, lender receipt and
publication, effect custody, and real-fixture entry.

The real maintained row must report independently joined generated activity
and one canonical CallExt completion per executed counter update. Focused real
BEAM laws must establish exact results, reductions, source and frame state,
non-Small fallback, pre-effect refusal, stops at every source boundary,
sticky pressure, code-epoch interruption, trace-generation handoff, original
Pending settlement, and no effect replay. On any Pending, handoff, deopt,
error, or owner change the generated suffix must stop.

Compare the same-source release candidate and ordinary executor in the
maintained full-row harness. Require at least 20 percent paired CPU
improvement and no regression on affected controls. Stop at the first failed
semantic law, activity proof, or performance gate. Keep raw evidence outside
Git; retain the source plan and acceptance rule here, and record the measured
decision in ADR 0054.
