# 0054: Select the scoped term-control native product

Status: Accepted (scoped term-control ABI 3.0 selected; counter-loop ABI 3.1
and ABI 3.2 experiments rejected)
Date: 2026-10-10
Amended 2026-10-11: reject the ABI 3.1 counter-loop qualification after its
full-row measurement failed to establish the required CPU improvement.
Amended 2026-10-12: reject the ABI 3.2 whole counter-loop experiment at its
semantic gate.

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
realistic measured-gain requirement applies. Raw evidence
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
ordinary execution, about a 2.2 percent improvement, while retired
instructions rose. That gain does not pay for a separate native product. The focused real-fixture law proves the
normal Executor can enter the generated region for a short warm call; ABI 3.1
activity was not separately established for the full measured row.

Reject the ABI 3.1 product and remove its product identity, artifact branch,
source plan, producer, loader path, and invocation route. Do not leave a
compatibility variant, selector, or shadow authority. Preserve the existing
integer ABI 2.0 and scoped term-control ABI 3.0 contracts, default behavior,
VM-local service, generation authority, and production RunLease. The
feature-gated candidate does not authorize promotion of ABI 3.0 or change its
separate qualification requirements.

## Amendment 2026-10-12: reject the ABI 3.2 counter-loop experiment

The ordinary scheduler control for the maintained
`subsys_counters:add_loop/2` fixture completed with one worker and eight
iterations, returning `{1, 8, 8}`. The scheduled candidate raised
`MalformedLexicalOperand` at the first loop move from X1 to Y0, at BEAM
instruction 47. No selected `counters:add/3` callsite events were observed
before the failure. Product entry was not instrumented, so this does not prove
that generated entry was never reached. The evidence does not establish how
lender frame and root publication contributed to the failure.

Reject the ABI 3.2 experiment at the semantic gate. Delete its persistent
product identity, key branch, manifest roles and graph validator, source plan,
and invocation path. Product discriminator 5 and role codes 12 through 14
remain unrecognized, like the rejected ABI 3.1 discriminator 4. Preserve the
ABI 3.0 product and all existing ABI 3.0 and integer product contracts.

No CPU comparison was run after the semantic failure, and this experiment
makes no CPU claim. It does not authorize a replacement counter-loop
experiment or default promotion. Any future generated-loop proposal first
needs source-level proof of the original lender's whole-entry refusal, frame
growth, and frame and root materialization at each source boundary. This
record grants no further experiment; a new decision is required before that
work is considered. Raw diagnostic output remains outside Git. The
[maintainer experiment](../perf/mixed-scalar-loop-experiment.md) records the
bounded result; this rejection does not close the wider OTP performance
recovery goal.
