# 0054: Select the scoped term-control native product

Status: Accepted (scoped term-control ABI 3.0 selected; ABI 3.1
counter-loop qualification rejected; separate ABI 3.2 counter-loop experiment
selected for bounded private qualification)
Date: 2026-10-10
Amended 2026-10-11: reject the ABI 3.1 counter-loop qualification after its
full-row measurement failed to establish the required CPU improvement.
Amended 2026-10-12: select a new ABI 3.2 whole counter-loop experiment without
changing ABI 3.0 or reopening ABI 3.1.

Amends: ADRs 0009, 0042 and 0050.
Relates to: ADRs 0041, 0044, 0049 and 0053.

## Context

The integer product cannot execute the compound terms used by compiler type
functions. Enlarging its integer banks would not supply canonical map work,
tuple projection or their original suspension contracts. Performance recovery
needs a generated region that uses the selected C1/C3 owners throughout.

The real combined `map_ops_test:term_control/2` fixture now produces an actual
three-context entry, clause body and local operation thunk. Its focused law
joins emitted helper constants and branch destinations to the original source
plan and checks the concrete provider geometry. The original interpreter
primitives and typed pending and Return consumers are available. These facts
select a product contract; they do not establish runtime invocation, complete
publication or a performance improvement.

## Decision

### Product and physical boundary

Select `ScopedTermControlAbi30`, persistent discriminator `3`, ABI `3.0`.
Do not retag the integer product, its key inputs, roles or exits. The initial
target remains little-endian Linux x86-64 with System V calling convention.

The public entry is:

```text
entry(runtime_context*, code_context*, frame_context*) -> u32
```

All contexts begin with the existing `AbiHeader`. The owning Rust types,
`offset_of` and `AbiLayout::of` define the consumed fields:

| Context | Bytes | Alignment | Fields after the header |
| --- | ---: | ---: | --- |
| Runtime | 40 | 8 | Installed operation helper at 24, original epoch reference at 32 |
| Code | 32 | 8 | Original owned plan reference at 24 |
| Frame | 40 | 8 | Original scoped invocation reference at 24, source ordinal at 32 |

The invocation scope borrows the original sealed execution loan, lexical
workspace, scheduler term lease, VM identity and atom resolver. Its single
move-only escape slot retains the actual pending or Return request and any
caught framework panic until the outer consumer restores the borrower and
takes them together. Catching a panic cannot replace or drop normal output.
No panic or arbitrary payload destructor may cross the helper's C boundary.
The original scheduler incident path handles the payload after restoration.
The scope stores no duplicate
term bank, roots, generation authority or paid phase. Replacing the draft's
primitive loan reference with this complete scope is an activation prerequisite.
Generated code never accesses the scope's internal Rust layout.

Retain the exact original epoch `Arc` outside the mutable execution loan.
The reference points to the module registry's existing atomic, whose Release
publication and Acquire observation remain unchanged. No replacement atomic
or reconstructed execution authority is admitted.

The helper signature is:

```text
operation(runtime_context*, code_context*, frame_context*, site_ordinal:u32,
          opcode_debit:u32, poll_before_operation:u32) -> u32
```

The runtime installs this pointer only inside the owning scoped bridge. Debit
and poll constants are checked observations of the sealed source plan and
actual cost model. A terminal pre-call escape has a zero debit because it
seats, but does not execute, the original `CallOnly`. Ordinary dispatch owns
that call's fee and effects. The poll encoding accepts only zero and one.
No raw term word or destination address crosses this boundary.

### Source and object commitments

Artifact-key v2 gains a separate mandatory branch containing the actual term
plan fingerprint and actual provider/helper layout fingerprint. Integer
constructors and accessors cannot create or read this branch. Truncated
encodings refuse. Changing a discriminator cannot qualify another product's
fingerprints: the producer must independently join the actual term plan and
provider layout before admission.

The plan fingerprint uses `DREAM.term-control.plan.v2` followed by a zero byte.
It binds the full semantic execution fingerprint from
`DREAM.term-control.execution.v1`, entry ordinal and ordered original sites,
including primitive family, successors, debit and poll obligations, plus the
source-derived grouped read spans and their exact terminal edges. The owned
plan and independent source/publication checks remain required; its digest
does not qualify runtime terms or replace an interruption receipt. Unsupported
semantic IR refuses instead of producing a placeholder fingerprint.

The layout fingerprint binds actual context sizes, alignments and consumed
offsets, header checks, the entry/helper/thunk signatures, scalar meanings and
the canonical word and lender contract. The concrete producer recomputes it
from its owning types and emitted protocol before accepting the key.

Append distinct definition roles `ScopedTermControlEntry`,
`ScopedTermControlBody` and `ScopedTermControlOperationThunk` at ordinals
`9`, `10` and `11`. Manifest v1 admits exactly these same-source definitions,
one catalog entry and two local bodies, with one entry-to-body call and the
complete inventory of body-to-thunk local x86 32-bit call relocations. Each
operation site emits its own thunk call. Only the thunk indirectly calls the
runtime-installed operation pointer. There are no external imports, material
definitions or additional indirect helper targets. Historical and integer
manifests reject these roles. The safe loader and text descriptor must join
the complete graph and actual prefix requirements before service admission.

### Control and original continuation

Helper results are Success `0`, original Fail `1`, Pending `2`, Terminal `3`,
RepeatOriginalOpcode `4`, BudgetBeforeInstruction `5`,
EpochBeforeInstruction `6` and BeforeInstructionDeopt `7`.
Entry/body exits are Return `0`, Pending `1`,
Terminal `2`, ProtocolFailure `3`, BeforeInstructionDeopt `4`, Budget `5`,
Epoch `6` and entry Refused `7`. The two result vocabularies are distinct.
Unknown outcomes terminate through the original protocol-failure path.

The generated CFG chooses the original clause edges. The lender independently
qualifies canonical IP through sealed direct edges before each primitive.
Debugger instrumentation and unsupported direct semantics deopt at their
original source before effects. Source advancement is never an arbitrary IP
setter. Every fitting result must name an original sealed successor.

Exact equality guards and register swaps consume the same canonical
interpreter operations and original semantic holder. A terminal `CallOnly`
escape normalizes intervening original zero-cost markers, seats the exact
unpaid call source and returns to ordinary dispatch. It performs no call,
trace admission, frame transition, intercept or callee nomination itself.

Use the original cost model, preemption policy, yield strategy, allocation
pressure and bounded slot-step accounting. An invocation-local step counter
bounds actual direct, primitive and repeated-point attempts. The original
native holder alone retains source and paid phase. A partial map point keeps
its paid receipt; completion clears it only after the original successor
commits. An interruption or refusal after debit preserves that phase.

Pending moves the exact existing request to ordinary Task materialization.
Collection occurs only after the execution borrower has restored the complete
original root inventory. Return transfers a rootless source-qualified request
to the ordinary return continuation, preserving authoritative X0, caller
frames, trace settlement and sentinel handling. Integer `publish_return`
cannot publish compound results. Binding and provider retirement stay outside
the active heap and resident borrower.

The complete region also groups ordered immutable read and move obligations
where the canonical source permits, preserving intermediate fail edges,
polls and debits. Selected tuple backing is qualified independently before
projection. Drop immutable guards before fitting mutation. A callback that
reopens an operation boundary for every guard is enabling code, not acceptance
of the intended structural region.

### Safety and performance opening

New invocation remains behind the owning backend's direct, default-off
`scoped-term-control-jit` feature. No default forwarding is selected. Keep its
unsafe code in one private audited invocation bridge. The existing mapping
exception and integer measurement do not qualify new helper invocation.

Before production promotion, qualify actual scheduled execution of the real
combined fixture, fitting and original pending completion, compound-key
continuation, capacity fallback, yield/resume, epoch interruption and ordinary
Return. Reuse existing map, root, fault, purge and pinned-OTP laws where their
behavior is unchanged. Required publication and whole-owner checks join the
actual emitted code, not only compiler declarations.

Use the existing same-host compiler and maintained performance harnesses for
the paired candidate versus same-source interpreter comparison. ADR 0009's
realistic improvement requirement remains at least 20 percent. Raw evidence
stays outside Git. Integrated gate and workspace nextest qualify promotion;
the final recovery acceptance uses the existing preflight. No machine execution
claim is derived from Miri, which cannot execute these generated mappings.

The integer product remains exact while it has consumers. Delete its duplicate
entry specialization once this product actually subsumes it with equal source,
debit, root, lifetime and performance qualification. Both use the one existing
VM-local service, generation authority and production RunLease. The broader
goal still requires every maintained metric to meet its pre-arc or pinned-OTP
ceiling; product selection or a narrow native gain does not close that goal.

## Amendment 2026-10-11: reject counter-loop ABI 3.1

A separate ABI 3.1 counter-loop region was implemented behind the existing
`scoped-term-control-jit` feature and measured on the complete `counters_add`
row. The same-source +S1 candidate increased retired instructions by 7.8
percent and reduced cycles by 2.1 percent versus ordinary execution. Paired
task-clock was 20.129 seconds for the candidate and 20.575 seconds for
ordinary execution, about a 2.2 percent improvement. It did not establish the
required 20 percent CPU improvement. The focused real-fixture law proves the
normal Executor can enter the generated region for a short warm call; ABI 3.1
activity was not separately established for the full measured row.

Reject the ABI 3.1 product and remove its product identity, artifact branch,
source plan, producer, loader path, and invocation route. Do not leave a
compatibility variant, selector, or shadow authority. Preserve the existing
integer ABI 2.0 and scoped term-control ABI 3.0 contracts, default behavior,
VM-local service, generation authority, and production RunLease. The
feature-gated candidate does not authorize promotion of ABI 3.0 or change its
separate qualification requirements.

## Amendment 2026-10-12: select a distinct whole counter-loop experiment

The rejected 3.1 experiment did not meet the CPU gate and did not establish
that its generated path ran across the complete measured row. Its identity,
producer, and consumer remain deleted. The live ABI 3.0 source plan also
admits only a zero or one slot Y frame, and its generated body calls the
original dispatcher for every `CallOnly`. Widening those contracts would
change a selected product and still leave the per-source interpreter
crossings that the maintained `counters_add` loop exposes.

Select a fresh, private `ScopedCounterLoopAbi32` product with native ABI 3.2
for one bounded experiment. Use persistent product discriminator 5 and its
own key branch, distinct source-plan and provider-layout fingerprints, and
manifest roles 12, 13, and 14 for the entry, body, and thunk. Complete the
producer, closed-object validator, loader, and invocation consumer. The new
product remains behind the existing direct
default-off `scoped-term-control-jit` feature. ABI 3.0 fields, fingerprints,
roles, key encoding, source plan, and invocation remain unchanged. Keep the
rejected ABI 3.1 discriminator 4 unrecognized; the 3.2 product uses fresh
discriminator 5. Do not reuse or widen `TermControlPlan`.

The source authority is an exact source-derived plan for the maintained
`subsys_counters:add_loop/2` shape. It owns the complete reachable semantic
IR, ordered source ordinals, original debit and poll obligations, two-slot
frame transitions, initialization and liveness of the Small count in Y0 and
canonical magic reference in Y1, exact original `counters:add/3` CallExt
sites, and the exact same-entry tail target. The maintained fixture proves
activity and semantics; admission derives from the actual module and IR, not
a module-name special case.

Admit only a positive Small count before effects. The original `Allocate 2`
must succeed through the existing dispatcher before the generated loop opens.
Within the closed window, generated SSA performs source moves and setup, the
Small decrement, logical frame close and reopen, and the same-entry tail
transfer. It accounts for each original source debit and step and performs
the exact latency, step-cap, young-pressure, and required code-epoch polls.
No operation receipt callback runs for each scalar source. The physical
two-slot backing can remain reserved only while this closed window is active
and no observer can see it.

Each executed original `counters:add/3` CallExt has one callback into the
original scoped lender. At callback and every stop, the receipt is joined to
the exact source, paid phase, remaining reductions, step count, source-specific
frame shape, live canonical roots, `y_top`, `stack_words`, and
`lastGcLiveHint`. The canonical Dispatcher remains the sole counter effect,
GC-root, and postlude path. Continue only after successful same-owner
completion at the sealed successor. Pending, handoff, deopt, yield, epoch
change, error, or owner change ends the generated suffix and cannot replay an
effect. No raw term word, term pointer, or independent root inventory crosses
the helper ABI; the scalar count may cross only as an integer.

The entry and body use the same three-pointer ABI 3.2 signature. Their
runtime, code, and frame prefixes are derived from the owning Rust types and
require 56, 48, and 64 bytes respectively, each aligned to eight bytes. The
closed object has one checked Entry, one local Body, and one local
CallExtThunk. Manifest v1 validates their exact same-source identities, two
local relocations, and absence of materials or external imports. Emitted
source receipts separately qualify the three bounded Body boundary calls and
the thunk's single indirect call through the original lender callback; those
indirect sites are not encoded as manifest relocations.

The only raw prefix recovery and generated-entry transmute live in the private
counter invocation bridge. The checked entry and sealed artifact qualify the
three stack prefixes before calling generated text. Callback pointer recovery,
prefix and plan checks, canonical dispatch, and scalar shadow refresh stay
inside the synchronous call while the original lender remains borrowed. Rust
panics are caught at that callback boundary and returned through the original
one-shot escape holder. Once generated execution begins, callback errors and
protocol mismatches retire the suffix as protocol failures; they never retry
the whole function entry. A clean base escape materializes `NoFrame` and
returns to ordinary bytecode for the original Move and Return.

Before entry, capture the selected trace-pattern generation while holding the
existing trace registry read guard, and drop that guard before generated
execution or effects. Before each hidden same-entry CallOnly, compare the
captured generation with an Acquire load. A mismatch materializes the exact
unexecuted CallOnly source and its paid phase for the canonical dispatcher,
which performs trace, code-query, debugger, and local-intercept gates. Retain
the existing code-load epoch atomic and its per-source Acquire polls. Reject
an initial call when its trace, debugger, code-query, or local-BIF route is
active. Keep the original call and reference values in canonical process
storage.

The full maintained `counters_add` row must independently report emitted
activity joined to this product and exactly one canonical CallExt completion
per executed update. Reuse unchanged Pending, root, and OTP laws. Add focused
real-BEAM laws for exact results, reductions, source and frame publication,
non-Small fallback, pre-effect refusal, parameterized source-bound stops,
sticky pressure, code-epoch and trace-generation exits, Pending settlement,
and no effect replay. Compare paired same-source release runs with the
ordinary executor. Require at least 20 percent CPU improvement and no
regression on affected controls; stop at the first failed semantic, activity,
or performance gate. Keep raw evidence outside Git. The
[maintainer experiment](../perf/mixed-scalar-loop-experiment.md) records the
source and receipt plan. This amendment selects no default activation and
does not close the wider OTP performance recovery goal.
