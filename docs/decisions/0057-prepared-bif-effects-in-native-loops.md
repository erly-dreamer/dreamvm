# 0057: Use prepared BIF effects in source-derived native loops

Status: Accepted (bounded default-off evaluation; promotion pending)
Date: 2026-10-12

Relates to: ADRs 0009, 0050, 0053, 0054, and 0056.

## Context

The ABI 3.3 mixed region was deleted after its complete counter row regressed.
It called the interpreter for scalar decrement, frame changes, moves, and the
tail edge. The ABI 3.4 complete loop passed its focused result and retirement
law and cut whole-command CPU by 14.84 percent at +S1 and 23.28 percent at
+S4, but was rejected under a since-removed 20 percent rule; its product and
feature were also deleted. Neither experiment selects a current loop authority.

The existing integer body already emits scalar arithmetic, branches, source
debits, and polls, but sends every `CallExt` back to bytecode. The scoped
term-control product retains canonical operations through a callback for each
source operation. Reusing either unchanged would retain the boundary that the
counter loop repeats.

The ordinary `counters:add/3` BIF prepares its fixed `ok` return before its
atomic update. Its `CountersAllocation` owns a fixed atomic array. A private
typed capability can therefore bind a validated resource and scalar operands
once, then invoke the BIF-owned update at each original `CallExt`. This may
remove repeated generic BIF argument projection and body setup while leaving
dynamic call routing and scheduler ownership canonical. The current profile
does not predict a speedup from this contract.

## Decision

### Product and source plan

Evaluate a new source-derived scalar-loop product using the existing integer
lowerer and service, with a fresh product identity behind the direct,
default-off `prepared-effect-loop-jit` feature in `dreamvm-jit-cranelift`.
Do not forward the feature through a facade. Do not reuse ABI 3.4, its
rejected tag or roles, or enable the ABI 3.0 term-control feature. The
native-code owner must assign unused ABI, product, and definition identities
before implementation. The closed object contains only its local entry/body
edge and the planned callout edge to the audited runtime bridge; the safe
loader validates the complete graph. The safe closed-object loader, VM-local
service, generation binding, and production RunLease remain the only artifact
and execution authorities under the selected C1/C3 runtime.

Admission comes from validated instructions, BIF registration metadata, and a
source-sealed role recipe. It must prove the complete guard, actual allocation
and frame transition, Ref and fixed-argument transfers, fixed `ok` result,
checked Small decrement, and same-function tail edge. Derive every X/Y role
from the pinned loaded instructions and their def-use/liveness facts; do not
assume a particular register holds the Ref across deallocation or tail call.
The plan admits no source by module, function, benchmark, or fixture name.

### BIF-owned prepared effect

Prepare the capability through the selected BIF while the original process
owner and canonical argument roots are available. Preparation must preserve
the BIF's validation order for argument types, resource tuple and backend,
magic-reference identity, index and delta, and cell bounds. It is allowed only
when the source recipe proves those operands unchanged. Any preparation
failure returns to ordinary dispatch at the current source before an effect.
The capability is a private, non-Send typed Rust value held only in the
nonescaping invocation scope. It may retain the BIF-owned resource owner and
validated scalar operands, but no BEAM term, ExecutionWord, register address,
or heap view. The payload-bearing canonical Ref remains in the original X/Y
inventory. A resource `Arc` in the capability is not a GC root and cannot
substitute for that Ref.

At each planned `CallExt`, the generated body enters one narrow local callout.
The callout is reachable only after the original invocation frame has
published the source debit and passed its poll, and the original dispatcher
has performed dynamic MFA resolution, trace and intercept preflight, and
selected the exact BIF that prepared the capability.
The BIF-specific cost is charged on every call as well as the source opcode
debit. The BIF uses the same BIF-owned effect primitive as ordinary dispatch
to perform exactly one atomic update and return its typed fixed result. The
fixed `ok` result is prepared by the ordinary BIF return path before the
atomic update; it remains in ordinary outcome custody and is installed in the
original process destination. No result term is stored in generated state.
The capability must not duplicate BIF semantics or aggregate updates. The
original dispatcher runs the successful-instruction postlude once and
validates the exact successor.

The capability is valid only for unchanged, source-proven operands and a BIF
contract that cannot allocate or mutate VM heap, collect, suspend, or fail
after the declared resource effect begins. If tracing, interception,
breakpoint state, source identity, generation, or an operand no longer
qualifies, drop the capability and let ordinary dispatch own that source
before the effect. A completed effect is never retried through bytecode. A
post-effect postlude, owner, or successor failure preserves the consumed
operation outcome as the original pending or handoff result. It cannot be
reported as a pre-effect deopt or source replay.

The new callout is a product-specific closed ABI edge using the existing
private audited JIT invocation bridge. Its context carries opaque scoped
references and typed scalar/source receipts only. It adds no raw term bank,
heap authority, generic per-source callback, second interpreter, or
foundation representation. The existing integer product does not authorize
this changed ABI. Keep any unsafe callback invocation inside the existing
single audited bridge under the new direct default-off feature and ADR 0009's
performance gate. No unsafe code is added elsewhere. If the bridge cannot
remain within that boundary, stop and obtain a governing ADR before code.

### Roots, polls, and retirement

Generated code executes only source-proven scalar and frame/control steps.
The original dispatcher and invocation frame remain the source of debit,
step, poll, and settlement state. The generated body follows the sealed
source order and performs each original source poll before its operation,
without a helper callback for pure interior steps. CallExt routing, code and
trace observations, breakpoints, intercepts, and the canonical postlude remain
per call. A self-tail edge is admitted only when its call-count, trace,
breakpoint, code-query, and debugger observations are preserved at that
source or force an exact-source exit; an entry snapshot cannot suppress a
mutable observer.

The role recipe proves that a payload-bearing canonical Ref root remains
continuously present in the original X/Y inventory while the frame opens,
closes, and transfers arguments at the tail. It may retain the capability
across a frame transition only while that root-continuity proof holds. The
capability's resource `Arc`
does not prove root liveness. Drop the capability while the canonical Ref is
still in the original inventory, before clearing its last certified root.
Before any exit that can yield, collect, transfer the owner, or resume
bytecode, retire the capability first. Materialize the exact original frame,
source, debit phase, and live roots before returning to the owner. Allocation
refusal remains after the taken guard and follows the original request and
resume path. Non-Small decrement and overflow exit before that source; prior
effects remain completed once.

Successful `Allocate` capacity checks may use a term-owner-issued scalar
snapshot and the owner's exact shared saturating predicate. The snapshot is
valid only within the uninterrupted original slot loan. Capacity success does
not clear sticky pressure. A predicate miss enters the original, already-paid
Allocate operation at that source, preserving its live hint, capacity request,
pressure and preemptible refusal without another debit or poll. Before any
CallExt or exit, publish the original physical frame, canonical roots, stack,
live hint and source phase. Refresh the snapshot and live hint after the
complete canonical CallExt and postlude. No snapshot survives collection,
yield or owner transfer; scalar stack accounting does not replace physical
frame reconstruction.

### Qualification and stop condition

Use the maintained real counter fixture and pinned OTP result. The focused
law must prove actual generated activity, exact per-CallExt effects, the
source-derived Ref transfer through the physical frame and tail edge,
fixed-result publication, capability drop before every owner or root handoff,
and exact budget/yield/resume accounting. Include a failure after at least one
completed effect to prove that resumption does not replay it. Reuse existing
trace, epoch, allocation, GC, and exception laws where they exercise the same
boundary.

Run one paired whole-row screen against the ordinary C1 path on counter S1.
S4 and append must show no material regression under the existing paired-run
rules. Keep the candidate when its measured gain pays for its added code, per
`docs/stewardship/performance.md`. Stop and delete it on failed semantic
qualification, or when it is slower or not worth its complexity; do not add
rescue rounds.
The broader recovery goal and its pre-arc/reference ceilings remain unchanged.

## Consequences

This selects a bounded default-off evaluation, not production activation. It
changes neither ABI 2.0 nor ABI 3.0 and does not revive ABI 3.4. Safe runtime
preparation and root recipes remain mandatory; the private invocation edge
has only the feature-gated algorithm permission described above. Promotion
requires the semantic and performance gates. The decisive question is whether the
prepared BIF callout removes enough repeated generic argument and operation
setup to pass the complete counter gate while retaining the exact original
dispatcher, root, and retirement contracts.
