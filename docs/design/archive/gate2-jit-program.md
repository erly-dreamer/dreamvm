# Gate-2 JIT program

Status: Closed. The v0.6-era JIT performance program. ADR 0023 dropped its
1.5x bar and ADR 0024 shipped default-on JIT; current performance work is
tracked in [plans](../../plans/README.md). Kept because ADRs 0023 and 0024
cite it.

This document describes the remaining path from DREAM's selective Cranelift
tier to useful native coverage of ordinary OTP and application code. Read it
with the [JIT crate scope](../../crates/dreamvm-jit-cranelift.md), which is the
authority for the implementation that exists today. The
[BeamAsm study](../jit/beamasm-architecture-study.md) explains the reference design,
and the [capability map](gate2-capability-map.md) records the corpus evidence
that led to this program.

The central problem is coverage. DREAM already produces good native code for
the compute-heavy regions it admits, but real Erlang and Elixir code combines
cross-module calls, funs, exceptions, bit syntax, process operations, and
Y-register values. Most hot application functions therefore stay in the
interpreter.

## Target architecture

The intended end state is module-level native coverage over a versioned,
per-MFA dispatch table. Every reachable function has a dispatch slot for the
active code generation. The slot points either to a compiled entry or to an
interpreter trampoline. Compiled callers resolve calls through those slots
instead of baking a target address or leaving native execution at every module
boundary.

DREAM keeps its process-owned continuation stack as the Erlang frame model.
It is already yield-safe and visible to the garbage collector. BeamAsm's use
of the machine stack as the Erlang stack does not transfer cleanly to a
Cranelift-hosted, moving-young-generation, safe-Rust VM. The interpreter
remains the semantic fallback for cold code, unsupported shapes,
deoptimization, and exceptional paths.

Three constraints apply to every increment:

- BEAM results, exceptions, reductions, and hot-code replacement must remain
  equivalent to the interpreter and the pinned OTP release.
- A compiled body must return before it can exhaust its reduction budget,
  native stack allowance, or young-generation allocation allowance.
- Live terms must be materialized in process-owned roots before yield,
  deoptimization, unwind, or collection. DREAM does not add stack maps merely
  to imitate BeamAsm.

## Coverage track

### A0: versioned dispatch slots

**Status: LANDED and measurement-gated PROCEED (2026-07-17).** The slot,
trampoline, lowering, and correctness matrix are in
`crates/dreamvm-jit-cranelift` (`src/dispatch.rs` + the slot arms of the
`CallExt`/`CallExtOnly` lowering; `tests/dispatch_slot.rs`). The interleaved
counter verdict and the Mix-corpus admissibility count live in
[the A0 run record](../../perf/runs/a0-dispatch-slot-2026-07-17.md): the slot
indirection measured free against the baked native call (+0.12%
instructions), staying native through the slot beat the interpreted-caller
fallback ~3.6x in instructions on the checkpoint workload, and relaxing the
ext_call boundary alone admits 185 more Mix-corpus body-recursive functions
(536 -> 721). The pre-A0 baked scheme was the measurement control
(`DREAM_JIT_EXT_DISPATCH=baked`); A1 deleted it (the top-level knob and the
`ExtDispatchMode::Baked` public variant), leaving the versioned slot as the
sole cross-module scheme. A1 also deleted the nested baked external-dispatch
resolution. Recursion SCC members and their non-member call-outs remain
interpreted when they make cross-module calls; admitting those paths requires a
deoptimization design that preserves the call-out's staged input arguments.

The original increment description follows.

Build the smallest persistent, code-generation-aware per-MFA dispatch table.
A slot atomically publishes a pointer to one immutable native `{entry,
code_ctx}` target, not independently mutable entry and context lanes. It must
support a compiled target, an interpreter trampoline, replacement with a new
code generation, and safe retirement or purge of an old target. Publication
retains the target and its binding; reset-before-release and table-drop cleanup
also break mutual caller/callee retention cycles.
The existing VM code-load epoch can supply the generation signal, but the
slot layout and trampoline ABI need an explicit design before broad wiring.

This foundation is measurement-gated. Extend
`crates/dreamvm/benches/jit_call_paths.rs` with a hot compiled caller invoking
a real, non-inlinable callee through its own frame. Compare that path with the
current whole-region deoptimization at the call site, using interleaved wall
time and hardware instruction counts. Also measure how many functions in the
Mix compiler corpus become admissible when this one boundary is relaxed.

Proceed only if keeping the caller native materially beats region
deoptimization or unlocks enough real coverage to justify the added dispatch
machinery. If it does not, diagnose whether the remaining cost is frame
re-entry, boxed-term shims, or a cold callee before expanding the design.

Correctness coverage must include reload selecting the new target, purge
returning the slot to its trampoline, interpreter equivalence, and the
allocation/yield bound across the call.

### A1: general cross-module calls

**Status: LANDED with a narrowed safe boundary (2026-07-18).** Ordinary
head-level external calls use the versioned slot, and all baked external-call
dispatch machinery is gone. The first implementation retains whole-region
replay for admitted pure callers. It deliberately leaves a recursion SCC on the
interpreter when a member or non-member call-out makes `CallExt` /
`CallExtOnly`: ext-call argument staging can overwrite the call-out's inputs,
so replaying from those registers would silently pass the wrong arguments.
Native admission for that shape is separate future work requiring input-
preserving deoptimization; it is not part of the landed A1 claim. The current
contract and regression coverage live in the
[JIT crate scope](../../crates/dreamvm-jit-cranelift.md).

The original increment description follows.

Once A0's calling convention earns its place, allow compiled callers to stay
native across ordinary cross-module calls. The callee runs its own frame and
charges its own body. A callee deoptimization or heap shortfall must return
through a continuation that identifies the callee's module; the current
module-relative unwind offset is not sufficient on its own.

This is the main lever for the corpus's cross-module admission wall and for
the caller-side work in Mix compilation and `gen_server` dispatch. It should
be judged on real corpus activation as well as microbenchmarks.

### A2: general tail calls

Generalize native `CallOnly` and `CallExtOnly` lowering to any slot-resolved
target. Cross-module tail cycles must still charge reductions at every hop and
return to the scheduler before exhausting the burst budget. The optimization
must not turn a valid tail-recursive BEAM loop into unbounded native execution.

### A3: fun and apply dispatch

Resolve fun targets and runtime MFAs through the same table. Closure free
variables must match the interpreter's layout, and invalid funs, arities, or
MFAs must produce the exact BEAM error through the cold path. This increment
should reuse A0 and A1 rather than introduce a second dynamic-call mechanism.

### A4: cold exceptional paths

Admit functions whose hot body contains `try`, `catch`, or a possible raise by
splitting exceptional control flow back to the interpreter. DREAM need not
reproduce BeamAsm's native catch-stack scan to make an otherwise ordinary hot
body native. A fired exception must retain the exact class, value, and
stacktrace.

Sequence this after cross-module coverage. Corpus evidence shows many
exception-carrying functions are also blocked by external calls, so exception
admission alone is unlikely to move the application rows.

## Density track

Coverage keeps useful callers native; density keeps admitted code from paying
the boxed-term and shim cost on every operation. The tracks complement each
other, but neither is permission to add an optimization without a current
workload and native-activation proof.

### Bit-syntax state

The next substantial density candidate is to borrow a match context once at a
loop header, carry `bit_pos` as SSA state, decode supported fields natively,
and materialize the context only at an exit boundary. The borrow must use a
safe representation seam rather than hard-coding an `Arc` layout. This work
needs byte-identical interpreter comparisons, yield/deopt materialization
tests, and a fresh binary-parsing measurement.

### Compiler type facts

The Type-chunk side table and its narrow `IsInteger` consumer are retained,
but the broader guard- and overflow-elision experiment measured inside noise.
Do not treat type facts as queued Gate-2 work. Reopen a consumer only when a
guard-dense workload shows the guard in facts-off CLIF, its removal in
facts-on CLIF, and an instruction improvement outside noise. The current
contract and measurements are in
[measured type-fact rejection](../../perf/rejected/dreamvm-jit-cranelift.md#broader-compiler-type-fact-guard-elision).

Cheap arithmetic-lowering changes such as using Cranelift overflow intrinsics
still need a focused before-and-after counter result. Their small size does
not exempt them from the measurement rule.

### General term unboxing

Carrying cons cells, tuples, or other heap terms unboxed through a region is a
larger term-model decision. It must follow, not pre-empt, the term-construction
and ownership work shared by ETF, jiffy, message copy, and native interop. Any
proposal needs a root-lifetime proof across GC and deoptimization plus an
aggregate application win.

## Process track

Message-heavy work is a sibling program, not a reason to put process-table
policy in the JIT. The current decision is documented in
[Process-row end state](../scheduler/process-row-endstate.md): keep lifecycle records in the
table, avoid copying the full record at every slot, and admit process opcodes
only when a native region avoids a C-ABI transition per opcode.

The process-owned continuation stack remains the common frame model. A future
process-aware region may use A0's dispatch slots for calls, but the table does
not own mailbox, migration, timer, link, monitor, or exit semantics.

## Rust interop constraints

The dispatch ABI has consumers beyond generated BEAM code:

- A hot typed Rust-to-BEAM import should eventually be able to reach the same
  compiled entry as a JIT caller instead of recursively re-entering the
  interpreter/JIT boundary. Keep the callable seam shareable by generated
  interop code; do not make it a private compiler detail.
- Generated typed decoders should express recognizable guard-shaped checks
  where practical. Opaque host-side discrimination prevents the JIT from
  specializing those checks later.
- Changes to BIF lowering must preserve the fast bare-term entry for ordinary
  non-trapping BIFs. Do not force every call through a multi-variant outcome
  match.

These are interface constraints, not promises that every import or decoder is
compiled in v0.8.

## Paths not to revive without new evidence

Previous measurements rejected several tempting local changes: packed
continuation words, frequency-reordered continuation dispatch, unchecked
continuation growth, generic SSA reduction charging, register-resident call
state for generic bodies, per-op process shims, and lifecycle-record checkout
on every scheduler slot. The retained run documents explain those results.
Do not repeat them because an old task number or abandoned branch suggests
they were unfinished.

Likewise, native-stack Erlang frames, mid-region native GC, and a complete
native exception engine are not prerequisites for the current coverage plan.
They require new evidence that the continuation-and-deopt model has reached a
measured ceiling.

## Next checkpoint

A0's bounded measurement and ABI design is DONE and positive (see the A0
status above and the
[run record](../../perf/runs/a0-dispatch-slot-2026-07-17.md)). A1 is also on main
under the narrowed status above; there is no baked external-dispatch cleanup
left. A2's general slot-resolved tail calls are the next named coverage
increment. The separate recursion/deopt problem remains explicit and must not
be described as native until input-preserving replay exists. Select either
increment against fresh corpus and counter evidence and coordinate it with the
concurrently owned performance program. Independent measured bit-syntax
density and process-row work may continue, but the rejected Type-chunk
expansion is not an active parallel lane.
