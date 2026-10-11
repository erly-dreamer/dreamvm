# 0054: Select the scoped term-control native product

Status: Accepted (counter-loop selected; feature-gated qualification selected,
promotion and performance pending)
Date: 2026-10-10
Amended 2026-10-11: select bounded counter-loop qualification under ABI 3.1;
feature-gated normal-executor measurement is allowed, promotion remains pending.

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

## Amendment 2026-10-11: bounded counter-loop qualification

The current ABI 3.0 plan does not describe a two-slot frame, a selected static
BIF effect, or a backward self-tail edge. A complete counter-loop region
therefore needs a distinct closed product identity. Keep
`ExecutionWordIntegerAbi20` and its ABI 2.0 key path unchanged. Keep ABI 3.0's
encoding and assigned meaning unchanged; it cannot qualify the new plan. The
current `NativeExecutionProduct` mapping assigns persistent discriminants 1,
2, and 3, and `from_artifact_discriminant` does not recognize 4. Select 4 for
this product. Do not retag or reinterpret an existing product.

Select `ScopedTermControlCounterLoopAbi31`, ABI 3.1, behind
the existing direct default-off `scoped-term-control-jit` feature. This adds
no feature, runtime selector, shadow path, owner, or default forwarding. It
does not change ordinary default execution. The normal `Executor` may
nominate and enter an exact ready ABI 3.1 artifact in this feature-gated
composition for runtime qualification and measurement. This does not promote
the candidate. The new product and distinct plan fingerprint are required
because the frame and effect contract differ, not to version a benchmark
function.

Recognize a complete region from loaded `CompilerExecutionIr`, ordered source
actions, initialized-register proof, and the resolved loaded BIF-table entry.
The function or module name is not an admission condition. The plan covers
the zero-count return and the nonzero loop actions: allocate two slots, save
the count from X1 in Y0 and the reference from X0 in Y1, set the literal BIF
index and increment in X1/X2, invoke the exact static `counters:add/3`,
decrement Y0, move Y1 to X0, deallocate, and tail-call the same target. The
certified backedge remains in this generated region. Other calls to
`counters:add/3` remain interpreted.

Entry consumes the existing scheduled local-call loan under the original
`NativeLocalCallLoan`, process term scope, and production `RunLease`. For a
qualified head, the zero clause returns `ok` before inspecting `Ref`, even
when `Ref` is invalid. A positive Small count qualifies for the generated
loop, subject to the source-boundary hook checks below. Negative Small counts,
including `FIXNUM_MIN`, and non-Small counts decline before the effect;
ordinary bytecode retains their behavior. For admitted counts, invoke the
selected BIF once through its checked `BifArgs` from the original term scope
and canonical BIF-table route. That route remains the sole owner of handle
and index validation, bounds checks, atomic update, result, and exception
semantics. Y0/Y1 are canonical roots only while the two-slot frame is
allocated. Ordinary deallocation removes them before `CallOnly`. X0/X1 carry
the reference and next count over the backedge. The next iteration allocates
a frame and saves them again. No native root bank, copied term word, or
pointer outlives the original loan.

Charge source `CallExt` and `CallOnly` at their original loci using
`StandardCost` and the selected process scaling. Derive the BIF debit from the
exact loaded entry through `table.reduction_cost(bif, args)` and checked
`BifArgs`; apply `P::COST_MULTIPLIER_NUMERATOR` and
`P::COST_MULTIPLIER_DENOMINATOR` as the selected interpreter route does,
including its saturating arithmetic. Take and charge `NativeCall` extra
reductions once with `call.take_extra_reductions()` after dispatch, with the
same scaling. `GcBif2` retains the current zero fixed arithmetic baseline for
`erlang:-/2`; do not substitute that BIF's ordinary call cost. For the current
table and default scaling, the example costs one `CallExt`, one selected
counter-BIF body reduction (the current table cost is one), and one
`CallOnly`. Derive these values rather than hard-code them. This does not claim
to close the recorded OTP BIF-through-`CallExt` parity gap. Keep every original
poll, epoch check, and bounded step observation.

Preserve original call hooks at their source boundaries. `CallExt` retains
selected-call trace, ordered interception, and breakpoint dispatch. `CallOnly`
retains local-call trace, breakpoint, save-calls, and callee admission. The
untraced loop remains generated. If a live hook needs ordinary dispatch,
`CallExt` exits before the BIF at its exact source and paid phase. A
`CallOnly` exit occurs after the completed BIF at its exact source and paid
phase, and cannot replay that effect.

Unsupported values or failed qualification decline before the effect at the
original source and paid phase; they do not raise early. For a positive Small
count, invalid handles or indices take the selected BIF's original pre-update
exception path. A returned fixed `ok` is retired directly to the exact
CallExt successor. Every other returned callback outcome retains the original
paid CallExt request for canonical one-shot settlement at that same source;
settlement must not redispatch the callback. Any yield or epoch exit after the
atomic effect publishes canonical words, exact successor, and paid phase. If
it occurs before subtraction, resumption starts at that subtraction; if it
occurs after subtraction, resumption starts at the later original source.
Neither path revisits the completed BIF.

Use plan domain `DREAM.term-control.counter-loop.plan.v1` and layout domain
`DREAM.term-control.counter-loop.layout.v1`, each followed by a zero byte.
The plan binds the loaded semantic execution, zero and loop edges, ordered
source actions, two-slot frame and Y0/Y1 lifetime, exact BIF identity and
selected implementation fingerprint, source debits and polls, and
post-effect resume successor. The layout identity binds the actual provider
prefixes, helper signature, C1 lender, frame transitions, and operation
outcomes. Artifact admission still requires exact product, plan, and layout
equality; an ABI 3.0 artifact cannot be retagged or admitted as ABI 3.1.

This amendment selects feature-gated runtime qualification only. Keep the
existing invocation bridge, C1/C3 owners, and production `RunLease`. Require
exact fallback and no-replay proofs, pinned-OTP behavior, and integrated
checks. Before considering promotion, require at least a 20 percent CPU
improvement on the complete realistic `counters_add` row; a narrow generated
loop microbenchmark is insufficient. Promotion also requires the broader
performance basket and preserves the existing default until that evidence and
review are complete.
