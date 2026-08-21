# Native statepoint kernel

## Status and decision

Status: selected architecture for RA-6. Production generated execution remains
disabled under the term and heap kernel migration until the admission and
validation gates in this document pass.

ADR 0050 fixes the activation order for this design. The current pre-5b
`LegacyOwningAbi12` product remains default-on. Slice 5b deletes every legacy
production admission and creates an interpreter-only era. Only after C1, the
completed C3 resident cutover with production `RunLease`, and the minimum C5
packet may one narrow new product open through the VM-local service, initially
default-off. No P1 through P4 proof, broad route conversion, or statepoint
precursor changes that order.

Implementation status: `dreamvm-native-statepoint` now contains a shared V1
static schema and fail-closed schema verifier precursor for the future live
and object paths. Its transient certificate borrows the complete
`CompilerExecutionIr`, owns each exact `ExecutionAction` and `SemanticEffect`,
and uses compact checked references from exception recipes into the action
inventory. `InstructionSite` gives instruction-wide and proven internal
actions one canonical source and target location. Logical `bs_match` command
sites retain roots and effects but withhold pre-state and actions until semantic
IR can independently prove the match-context type, whole-frame Y
initialization, and applicable tail-unit and initialized-X prerequisites.
`catch_end` derives its two construction-site facts only from the post-CFG
collector-safety proof that an exception path has every restored Y slot
initialized. A proven normal-only path retains no site. An exception-capable
path retains both distinct runtime-conditional sites until class proof exists.
`bs_match` still withholds site facts until its separate
physical-write and outer-validator authorities exist. The schema requires
complete semantic equality on rebinding. It is not a runtime
admission certificate. Production result construction is intentionally
impossible until real compiler authorities replace the test-only evidence
constructors, and no generated execution path consumes it.
The selected next consumer is a V1 owned, bounded, rejection-only audit packet
at the opt-in live-JIT/object-AOT observation seam. It is not implemented and
does not change runtime admission.
The certificate owns no execution-overlay clone, but its borrow keeps the
caller-owned overlay live for the certificate lifetime. It cannot become a
lifetime-free persistent artifact. A canonical semantic fingerprint and
independent runtime binding remain future gates. The rejection-only audit
packet is not that fingerprint. No zero, empty, absent, version-only, or
sentinel value may stand in for one.
The current owned overlay is itself cloned from `FunctionFacts`. Its requested
byte observation covers projected instruction, subsite, action, and direct
payload storage, but not the simultaneous semantic source, allocator headers,
or capacity slack. This is honest compiler-only double storage. The future
single-owner compilation handoff is the deletion boundary; until it exists,
peak measurements report both representations and allocator capacity.

This document selects descriptor-verified explicit publication as DREAM's
first production native root and reconstruction mechanism. A running process
uses a scheduler-local register bank under its `RunLease`. Generated code
publishes only the exact logical values named by a `StatepointDescriptor` into
writable bank or activation-spill slots. A yielded or suspended activation is
then compacted into process-owned state before the bank can be released or the
process can migrate.

The selection is deliberately narrower than "always use explicit spills."
Cranelift 0.133.1 has real user stack-map support, including automatic spills
and reloads for roots rewritten by a moving collector. That mechanism remains
a credible future optimization for transient GC calls. It is not the first
production mechanism because a machine-stack map does not describe DREAM's
logical deoptimization state and ceases to exist when the native frame
unwinds. Stack-map GC roots, deoptimization materializations, and suspended
continuation state are three different contracts.

This document makes the native-statepoint portion of the
[runtime authority protocols](../runtime-authority-protocols.md) concrete and
uses the product and binding order selected by the
[native execution contract](native-execution-contract.md), including the
per-artifact text handoff selected by
[ADR 0044](../../decisions/0044-per-artifact-native-text-ownership.md).
It adjudicates the candidates retained by the
[running-register storage tournament](../../perf/experiments/register-storage-tournament.md).
It is constrained by the selected
[term and heap kernel migration](../term/term-heap-kernel-migration.md), the
[native boundary substrate](native-boundary-substrate.md), and the
[compiler observatory](../jit/compiler-observatory.md). It does not change current
production behavior, amend an ADR, or authorize generated execution by itself.

## Outcome

The statepoint kernel has one purpose: native code may stop being an opaque
call that is safe only while nothing interesting happens. It must become an
ordinary executor of one process whose roots, continuation, effects,
reductions, exceptions, code generation, and takeover state can be named and
verified at every runtime boundary.

The selected contract has these properties:

- no collector guesses roots in machine registers;
- no process permanently owns a 1,024-word native register frame;
- every moving-GC root is in an exact writable slot while collection runs;
- every value needed by an exit has an exact logical materialization recipe;
- a suspended process owns all of its continuation and is independent of the
  scheduler and machine stack that last ran it;
- an effect has one typed commit point and is never replayed ambiguously;
- an exit retains the exact VM module-generation binding needed to interpret
  its descriptor and literals;
- the interpreter can reconstruct state without trusting generated code's
  control flow after the exit; and
- AOT and JIT use the same compiler execution IR, descriptor schema, verifier,
  helper catalog, and inspection artifacts while retaining their separate
  compilation and publication owners.

The first integrated proof favors a simple, inspectable mechanism over a
backend-specific shortcut. Later measurements may replace publication stores
at some GC-only call sites with Cranelift stack maps. They may not weaken the
logical descriptor, effect, suspension, or binding contracts.

## Current constraints that force the design

The current native implementation is useful evidence, but it is not the
target ABI.

- `JitFrame` is a 272-byte concrete frame with raw pointers and ad hoc status
  and payload fields. Generated helpers share a uniform five-argument
  `extern "C"` shape even when their effects differ.
- Native entry lazily grows the process X vector to 1,024 terms, an 8,192-byte
  requested payload that the process retains after native return. The compact
  frame therefore hides a material process-density cost.
- Thread-local `JitScratch` requests 256 Y homes and 8,192 continuation words.
  Nested fallback can retain more than one scratch owner.
- `LeafJitOutcome`, `UnwoundFrame`, `NativeRecursionYieldState`, frame status
  fields, and thread-local deopt signals encode overlapping fragments of an
  exit protocol. They do not form one exhaustive reconstruction schema.
- Several pure paths can restore entry arguments and replay a whole region.
  That is not a general deoptimization mechanism once allocation, effects,
  arbitrary migrated terms, exception state, or precise reduction charging is
  admitted.
- Process-aware paths have bespoke continuations because send, receive, and
  wait cannot be replayed after an observable action.
- Rust shims currently dereference raw frame pointers directly and are not all
  wrapped in `catch_unwind`. Unwinding through generated `extern "C"` frames is
  forbidden.
- Current code publication retains a `PublishedNativeTarget` with an exact
  `CodeBinding`, which is the right lifetime direction. Raw-address lookup and
  a retirement graveyard remain implementation backstops, not a complete
  active-frame and suspended-continuation lease protocol.
- The moving collector accepts mutable root slots and rewrites them in place.
  The scheduler currently scans the complete allocated X and Y storage because
  an earlier narrowed liveness inventory was unsound. A native replacement
  must prove exactness before it removes that conservative production defense.
- The term migration selects a copyable, non-owning word and a compacting
  generational process heap. It globally disables generated execution until
  native entry, roots, helpers, literals, exceptions, and returns accept
  arbitrary migrated inputs safely.

The
[current-native statepoint observation](../../perf/experiments/current-native-statepoint-observation.md)
also names what is not known. Static statepoint counts do not reveal dynamic
frequency. Current diagnostics do not report post-allocation physical spills
or root locations. Zero explicit backend stack slots in that packet does not
mean register-allocation spill traffic is zero.

## Keep three lifetimes separate

Treating all saved values as one "stack map" is the easiest way to make this
design unsound. The kernel distinguishes three inventories.

| Inventory | Required lifetime | Contents | Owner while live |
| --- | --- | --- | --- |
| GC roots | One operation that may move the heap | Exact mutable term-word slots that the collector may rewrite | Published running activation, or resident suspended state |
| Materialization values | Until generated execution resumes or an exit is reconstructed | Roots plus non-root values, frame shape, source position, continuations, and outcome-specific inputs | Running activation, then a typed exit when needed |
| Suspended continuation | Across scheduler slots, migration, code reload, and tracing takeover | Compact process-owned materialization plus binding and resume authority | `ResidentBody` under its lifecycle owner |

A value can participate in more than one inventory, but the inventories are
not substitutes:

- A GC stack map need not retain a non-term integer used to reconstruct a
  guard or a pending continuation.
- A deoptimization map can identify a logical value without providing a
  mutable slot through which a moving collector can rewrite it.
- A complete machine-frame map still disappears when generated code returns,
  so it cannot be the storage owner for a parked or migrating process.

The descriptor describes all three requirements. The selected physical
mechanism gives each requirement storage with the right lifetime.

## Root mechanism adjudication

### Selected first mechanism: explicit verified publication

Generated code explicitly stores every descriptor-selected logical value into
a canonical writable location before entering a collecting, effectful,
suspending, or exit-capable runtime operation. X values normally publish into
their logical slot in the scheduler-local running bank. Y values, native
temporaries, and values without a stable bank identity publish into an exact
activation spill. The descriptor, not an allocation extent or a conservative
scan, selects which slots enter `RootInventory`.

This wins the first production proof because:

- the collector receives ordinary mutable locations and can rewrite moving
  term words directly;
- logical identities and physical locations remain explicit before and after
  backend register allocation;
- the same materialized values can be copied into a compact process-owned
  suspension without inspecting a machine frame;
- scheduler migration never depends on a source scheduler's stack pointer;
- reconstruction includes non-root values and effect state rather than only
  pointers;
- source and subsite attribution survives AOT object emission and JIT
  publication; and
- forced-GC and poisoned-slot tests can enumerate and mutate every expected
  root independently of Cranelift internals.

"Explicit" does not mean "write all X registers." The verifier emits exact
masks, and counters report words published and reloaded per dynamic
statepoint. A descriptor with unresolved backend-dataflow roots is rejected.

### Retained future hybrid: Cranelift user stack maps

The pinned Cranelift 0.133.1 API is more capable than the older DREAM guidance
assumed:

- `FunctionBuilder::declare_var_needs_stack_map` and
  `declare_value_needs_stack_map` mark GC-managed CLIF values;
- frontend liveness finds marked values live across safepoints;
- the safepoint spiller creates explicit stack slots, inserts stores, attaches
  `UserStackMapEntry` values to the safepoint, and rewrites later uses as
  reloads;
- Cranelift currently treats non-tail calls as safepoints;
- compiled `UserStackMap` entries expose the type and stack-pointer-relative
  byte offset, and the finalized machine buffer exposes return-address,
  frame-span, and map triples; and
- the documented reload behavior explicitly permits a moving collector to
  rewrite the spilled slot during the call.

These claims come from the pinned package sources:

- `cranelift-frontend-0.133.1/src/frontend.rs` documents both declaration APIs
  and runs `SafepointSpiller` during builder finalization when marked values
  exist;
- `cranelift-frontend-0.133.1/src/frontend/safepoints.rs` computes liveness,
  emits `stack_store` at marked definitions, appends one `UserStackMapEntry`
  for each marked value live at the call, and rewrites later uses with
  `stack_load`;
- `cranelift-codegen-0.133.1/src/ir/user_stack_maps.rs` defines a safepoint as
  a non-tail call in this release, identifies entries by CLIF type, stack slot,
  and slot offset, and states that the producer remains responsible for
  identifying GC values; and
- `cranelift-codegen-0.133.1/src/machinst/buffer.rs` associates each finalized
  map with the instruction's return PC and active frame span, while
  `UserStackMap::entries` resolves entries to SP-relative byte offsets.

After module definition, `Context::compiled_code()` exposes the public
`CompiledCode.buffer`, and `MachBufferFinalized::user_stack_maps()` exposes the
final triples. DREAM would need to retain them before clearing the context.
These semantics must be rechecked when the pinned Cranelift version changes.

That is a real moving-GC mechanism, not an unavailable hypothetical. It still
loses the first-mechanism adjudication for DREAM:

- maps are tied to non-tail-call safepoints, not every semantic yield, side
  exit, interrupt poll, or takeover point;
- entries describe physical frame offsets and CLIF types, not DREAM logical X,
  Y, continuation, exception, reduction, or effect identities;
- the runtime must reliably find and walk the generated caller's stack pointer
  from a Rust helper on every supported target;
- the map is valid only while that machine frame remains active;
- it cannot migrate with a process or survive an unwind;
- it does not retain a `CodeBinding` or identify the VM module generation whose
  literal and helper context is active; and
- it does not materialize non-root deoptimization values.

After the explicit kernel is correct and measured, a hybrid may use Cranelift
stack maps at a transient, GC-only call whose generated frame stays active.
The descriptor still supplies logical root identities and all reconstruction
metadata. Admission must cross-check the finalized return-address map against
the descriptor and prove the runtime stack-discovery ABI. Suspension,
migration, effectful exits, and interpreter takeover still use process-owned
explicit publication. The hybrid is selected only by counters showing that it
removes meaningful publication traffic without increasing code, metadata,
unwind, or platform cost.

### Rejected universal mechanism: fixed process homes

A fixed home for every logical register makes reconstruction simple, but the
current 1,024-word X expansion demonstrates the cost: every process that ever
enters native code can retain an 8 KiB payload. Fixed homes also force routine
loads and stores even when a generated region keeps a value in SSA or a
machine register.

The architecture retains logical register identities, not permanent physical
homes. One scheduler-local bank may cover the complete logical X namespace for
the process that currently holds the run lease. A stopped process retains only
its exact compact state. This moves the large capacity from per process to per
active scheduler and keeps suspension density proportional to live state.

### Rejected mechanism: nonmoving trace maps

A trace map that records object addresses without writable roots can observe a
nonmoving heap, but it cannot authorize the selected compacting collector.
Switching native processes to a nonmoving heap would create a second term
kernel, preserve fragmentation, and make interpreter/native transitions a
representation boundary. That conflicts with arbitrary migrated inputs and
the one-word contract.

A nonmoving safe collector remains useful as a diagnostic oracle. It is not a
production native mode and cannot justify omitting rewrite tests.

## Reconciliation with older guidance

The [BeamAsm architecture study](../jit/beamasm-architecture-study.md) correctly
captured the then-current slot-boundary model: materialize roots before a
native region suspends, let the scheduler collect after return, and do not
guess roots in native registers. Its blanket conclusion, "Do not add stack
maps," is historical rather than an RA-6 mechanism constraint.

The retained invariants are:

- a collector never scans arbitrary machine registers;
- checked bump allocation may run between statepoints when the reservation
  proves that collection cannot occur;
- generated code must publish before it yields, returns to a collecting
  boundary, or permits runtime collection; and
- adding per-allocation materialization where no collection can happen is
  unnecessary work.

The superseded parts are:

- slot boundaries are not sufficient once a helper can collect and return to
  the same native frame;
- materializing the complete allocated register extent is not acceptable as a
  permanent safety strategy;
- backend stack maps are not forbidden, because the pinned backend now proves
  spill, rewrite, and reload at call safepoints; and
- native state can no longer rely on owning `Term` clones to make missed roots
  appear safe.

The new rule is precise: every operation that can move storage is a semantic
statepoint, and every live heap-bearing value at that statepoint has one exact
writable root location. The first implementation supplies that location
explicitly. A later backend location encoding may replace it only for the
subset whose complete lifetime contract it satisfies.

## Selected running and stopped storage

### Running storage

One `RunLease` authorizes one process activation. While generated code runs,
the activation may use:

- a scheduler-local logical X bank, large enough for the admitted function's
  verified extent and reusable across processes;
- generated SSA values and ordinary machine registers between statepoints;
- an exact activation spill for Y values, compiler temporaries, native call
  continuations, and published values without a bank home; and
- borrowed heap, stack, reduction, interrupt, and binding cursors reachable
  only through the run lease.

The bank is an execution resource, not resident process storage. Its owner is
identified by VM, PID generation, directory generation, resident-owner epoch,
run-lease epoch, and activation epoch. A mismatched identity fails closed. The
bank never remains authoritative after its activation publishes a suspension
or releases the run lease.

The first implementation may allocate a simple exact activation spill. Pool
shape, size classes, inline capacity, remote return, and reuse policy remain
tunable. The architecture requires that a local spill have one owner and that
its live extent be reported. It does not require a particular allocator.

### Stopped storage

A yielded, suspended, or taken-over process retains a
`SuspendedNativeState`, conceptually:

```rust
struct SuspendedNativeState {
    at: OwnedBoundStatepoint,
    spill: CompactNativeSpill,
    reductions: ReductionLedger,
    interrupt: ObservedInterrupt,
    effect: EffectCheckpoint,
    action: SuspendedAction,
}
```

This is normative pseudocode, not a claim that these Rust types already
exist. `CompactNativeSpill` stores only descriptor-selected values and frame
records. It owns or roots everything it retains, is `Send` when the process is
migratable, and contains no scheduler pointer, thread-local scratch address,
machine return address, or borrowed `ExecutionState` reference.

The descriptor table is immutable and shared. The stopped state retains a
binding lease plus a descriptor ordinal rather than copying the descriptor
into every process. Density measurements account for both per-process payload
and shared metadata.

## `StatepointDescriptor`

The descriptor is immutable, VM-neutral compiler output. Its normative shape
is:

```rust
struct StatepointDescriptor {
    schema: StatepointSchema,
    id: StatepointId,
    definition: DefinitionIdentity,
    source: InstructionSource,
    subsite: InstructionSubsite,
    frame: FrameRecipe,
    roots: LogicalTermMask,
    materialize: LogicalValueMask,
    sync_in: ExecutionFieldMask,
    sync_out: ExecutionFieldMask,
    reload: LogicalValueMask,
    locations: Box<[MaterializationRecipe]>,
    reductions: ReductionRule,
    interrupt: InterruptRule,
    effect: EffectProtocol,
    actions: ActionSet,
    exception: ExceptionRecipe,
}
```

### Identity and provenance

`InstructionSource` supplies the source-stable function identity and exact
module-global lowered instruction offset. `InstructionSubsite` distinguishes
an instruction from internal command sites such as a bit-match command or
conditional `catch_end` construction. `StatepointId` is unique only inside
one text artifact. It is never a VM generation key.

Exact runtime provenance has borrowed and owned forms:

```rust
struct BoundStatepoint<'binding> {
    binding: &'binding CodeBindingLease,
    descriptor: StatepointId,
}

struct OwnedBoundStatepoint {
    binding: CodeBindingLease,
    descriptor: StatepointId,
}
```

The binding identity includes the VM, exact module generation, code-load
epoch, helper-table generation, literal generation, native ABI, descriptor
schema, root-inventory schema, and text-artifact lease. This division lets
identical raw BEAM share VM-neutral text and descriptors while preventing an
exit from resolving a literal or import through the wrong VM generation.

Generated code receives its bound context at entry. It does not recover it
from a raw instruction address. A source digest proves identical BEAM input;
it does not prove that a VM-local module generation is current.

The running activation acquires one binding lease and local calls inherit it;
ordinary statepoints only borrow that lease. A cold exit or suspension
transfers an owned lease into `OwnedBoundStatepoint`. The contract does not
require an atomic reference-count operation at every helper or local generated
call.

### Logical values and materialization recipes

A logical value has a stable compiler identity and one representation:

- term word;
- unboxed integer;
- unboxed float;
- logical X, Y, or float-register value;
- frame or continuation field;
- heap, stack, reduction, or interrupt cursor; or
- recomputable value whose recipe names only already materialized inputs and a
  pure total operation.

`MaterializationRecipe` maps that identity to exactly one canonical location
at the statepoint:

```text
RunningBank(logical_x)
ActivationSpill(slot, representation)
ResidentField(field)
Literal(binding_ordinal)
Constant(bits, representation)
Recompute(operation, inputs)
```

A direct interior pointer into movable heap storage is never materialized
across a collecting statepoint. It is recomputed from a rewritten term root
after collection. A recompute recipe cannot allocate, raise, inspect mutable
global state, or perform an observable effect.

`Literal` is binding-relative, not a mutable process-heap root location. Its
ordinal resolves through the exact `CodeBindingLease`, which leases the exact
code-server-owned literal owner and compatible text. The descriptor does not
embed a process descriptor slot or generation.

A dynamic external-space term remains an `ExecutionWord` in a canonical bank or
spill slot. Its word names one cold process descriptor slot and word offset.
`RegionSet` validates owner generation, scope epoch, and the nonwrapping
`DescriptorSlotGeneration`, plus the complete qualified payload, bounds,
object start, and shape. Descriptor reuse advances only that slot generation
after a major or explicit full trace proves that no old qualified reference
survives. Exhaustion permanently retires the slot rather than wrapping. The
underlying Fragment, literal, or external payload may have its own owner
generation inside its manifest authority. It is not a second statepoint
location identity.

The current run or resident owner supplies the exact owner and scope
authorities around the qualified word. A detached exit record transfers the
Fragment, manifest, or code-binding owner needed for later installation, not a
5b attachment pin. A compact suspended spill uses the same three-clock
descriptor qualification and reuse contract as the term kernel. It does not
invent a native-only owner table. If 5c selects attachment, it extends the same
neutral descriptor-slot law rather than adding an attachment-table epoch.

The first production verifier includes every live dynamic `ExecutionWord` in the
mutable root mask, including one whose runtime tag selects an external owner.
The collector classifies that word, traces its qualified descriptor, and leaves
its owner-relative bits unchanged rather than treating it as a process-heap
address. A descriptor-known immediate or `Literal(binding_ordinal)` can stay
out of the mask because it is reconstructed without a dynamic slot and the
binding already leases its owner. Excluding another external-only value is a
future provenance optimization and requires an explicit manifest or binding
lease in the materialization, not merely a type guess.

Detaching or suspending an external value transfers the exact binding,
Fragment, or manifest lease before the running owner can retire.

Location aliases are rejected unless the descriptor explicitly identifies one
canonical slot and treats every other copy as dead. The collector rewrites the
canonical root. Generated code reloads or recomputes all live aliases from that
slot before continuing.

### Exact masks

The masks answer different questions:

- `roots` is the exact set of live dynamic term-word values held by native
  execution across the operation or any declared action. Each member resolves
  to one mutable canonical slot. The collector classifies immediates, external
  owners, and movable process addresses, retains external attachments, and
  rewrites only words affected by movement. Descriptor-known constants and
  binding-owned literals need no dynamic root slot. Process heap interiors and
  ordinary resident roots remain owned by the unified `RootInventory`; the
  descriptor adds only the current native activation's contribution.
- `materialize` is the exact set of logical values required to reconstruct any
  permitted action at this statepoint. It includes every root plus non-root
  values needed by frames, guards, continuations, exceptions, pending helper
  results, and outcome transfers.
- `sync_in` is the exact set of execution fields a runtime operation may read,
  such as heap and stack cursors, a materialized register, reductions, effect
  phase, mailbox cursor, or interrupt epoch.
- `sync_out` is the exact set of fields the runtime operation may mutate or
  define. Rewritten roots, heap and stack cursors, a helper result, reduction
  charge, exception state, and action state are named here when applicable.
- `reload` is the exact set of logical values that generated code must load or
  recompute before its `Continue` successor. It includes every rewritten root
  live on that successor and every helper-defined value used there. It need not
  include values used only by cold exits.

Required verifier relations include:

```text
roots subset-of materialize
reload subset-of materialize union helper-definitions
every root location is mutable and term-word typed
every sync input has one published source
every sync output has one declared writer
every allowed action's reconstruction inputs subset-of materialize
```

Masks are sparse sets over verified logical identities, not prefixes inferred
from vector length. A BEAM `LiveXPrefix` remains an authoritative semantic
input at its subsite. `BackendDataflow` is a request for compiler analysis, not
permission to publish an unknown set.

### Frame, action, and exception recipes

`FrameRecipe` names the exact pre-state and outcome transfer for X, Y, float
registers, call frames, continuation frames, and the active exception handler.
It derives from `FunctionFacts`, `InstructionState`, and reachable
`ControlFlowEdge` values and analyzer-owned internal-subsite facts. It does not
infer a missing edge from the opcode in a backend.

`ActionSet` exhaustively lists the outcomes that can cross the generated
boundary. A descriptor cannot return an unlisted numeric status. The initial
set is:

```text
Continue
Return
Yield
Suspend
Reenter
Raise
Deopt
Stop
Takeover
```

`ResumePoint` is also typed. Its semantic transfer target is one exact
`InstructionSite`, including an internal command or conditional-construction
subsite when applicable. It distinguishes retry before a source instruction,
transfer along one exact semantic edge, continuation after a committed
operation, and function return. A deopt is never implicitly "restart this
function from its entry arguments."

The descriptor's resume point is semantic. A compatible text artifact may map
it to a verified private resume entry that rebuilds generated SSA from the
`reload` mask. It is not a captured machine return address. If that entry or
its exact binding is unavailable, the runtime reconstructs the same point in
the interpreter.

`ExceptionRecipe` names the source position, active handler, restored frame
shape, exception root locations, stacktrace construction point, and the exact
normal or exceptional successor. If a source operation can raise before or
after a commit, those are distinct descriptor actions. An exception term and
its trace remain rooted through reconstruction.

## Statepoint publication protocol

Generated code is inactive while Rust borrows its published state. The
transition is:

```text
RunningPrivate
  -> Publishing
  -> Published
  -> RuntimeOperation
  -> Reloading -> RunningPrivate
  -> Exiting -> ResidentOwned
```

The steps are normative:

1. Charge the completed native prefix into the activation's reduction ledger.
2. Reserve every cold payload and compact-spill byte that an allowed action
   could require. Failure at this point is still pre-commit and interpreter
   recoverable.
3. Store every `materialize` value into its descriptor-selected location.
4. Publish the descriptor reference, exact live extents, execution cursors,
   effect checkpoint, and activation epoch with release ordering.
5. Construct a borrowed `ExecutionState<'run>` from the current `RunLease` and
   the published activation.
6. Register the descriptor's mutable `roots` slots with the process's one
   `RootInventory` before any operation may collect.
7. Perform the typed runtime operation. A moving collection rewrites those
   slots in place.
8. Apply only declared `sync_out` values and select one declared action.
9. For `Continue`, reload the exact `reload` mask, retire the publication, and
   return to generated code.
10. For any other action, build a typed `NativeExitRecord`, transfer its compact
   state into the resident owner, and unwind the generated activation before
   releasing the bank or run lease.

Steps 3 through 6 are infallible, non-allocating publication work while the
run lease prevents another mutator or collector from observing the process.
The unified root view rejects duplicate mutable locations before collection.
After an effect commits, the reserved exit owner makes action construction and
resident publication infallible except for process-fatal conditions that the
VM cannot contain, such as allocation abort or memory corruption.

The generated helper call is a memory boundary for every published slot. Its
CLIF declaration cannot claim that statepoint storage is read-only or
inaccessible. Publication stores remain before the call, and continuing loads
remain after it, so backend optimization cannot reuse a pre-collection SSA
word after the collector rewrites its slot.

Publishing is not merely a debug flag. The runtime refuses collection,
migration, re-entry, or takeover when an active generated frame has neither a
valid published descriptor nor exclusive private authority that prevents the
operation.

The statepoint does not copy resident roots already owned by `RootInventory`.
It contributes mutable native slots for the duration of the operation. The
unified inventory remains the authority for exception, mailbox, pending BIF,
deferred builder, distribution, and other cold roots.

### Root-inventory schema and dynamic scopes

An admission certificate binds the static `RootInventorySchema` version: the
set of root classes, their ownership contracts, and the API used to contribute
native slots. It does not retain or validate against a particular inventory
instance. Adding or changing a root class bumps that schema, invalidates
incompatible bindings and certificates, and keeps their generated entries
closed until recompilation.

Each statepoint creates a fresh dynamic inventory scope under the current
`RunLease`. That scope validates VM, process, resident-owner, activation, heap,
and collection epochs, then borrows the exact mutable slots for one possible
collection. It cannot escape the runtime operation. After movement, the scope
drops only after rewritten slots and the new heap epoch are visible to the
published activation. Generated code reloads before running privately again.

A later collection creates another scope and does not invalidate the static
certificate. It either rewrites process-owned suspended slots through the same
schema or observes a newly published running activation. No certificate caches
a root-scope pointer, mutable slot address, or collection epoch. Stale heap
epochs invalidate runtime state and raw derived addresses, not the verified
semantic schema.

## `ExecutionState<'run>`

`ExecutionState` is a borrowed capability, not a second process object. Its
normative shape is:

```rust
struct ExecutionState<'run> {
    lease: &'run mut RunLease,
    publication: &'run mut PublishedStatepoint,
    binding: &'run CodeBindingLease,
}
```

Accessors may lend disjoint mutable views of the register bank, exact spill
slots, process heap, stack, reductions, interrupt state, mailbox state, and
effect checkpoint only when the descriptor's masks authorize them. Helper code
cannot request an unlisted field by pointer arithmetic.

The lifetime enforces these rules:

- it cannot outlive the helper call;
- it cannot be stored in a future, trap, resource, exit record, or process;
- it is not `Send` and cannot cross scheduler threads;
- it owns no heap, process, code, or register storage;
- generated code cannot run concurrently while the borrow exists; and
- creating a second mutable process view while it exists is an invariant
  violation.

The implementation may internally use carefully audited unsafe code to bridge
the generated ABI, but the public runtime helper surface receives this borrowed
capability rather than the current raw field collection. Any unsafe native
boundary remains behind the crate feature and evidence requirements of ADR
0009.

## Helper classes

One uniform indirect helper ABI hides too much. The shared helper catalog
classifies each operation and is versioned into the code binding.

| Class | May collect | May suspend or exit | May commit an effect | Statepoint rule |
| --- | --- | --- | --- | --- |
| Inline | No | No | No | No call or publication |
| Leaf exact | No | No, except contained panic | No | Exact typed signature; panic landing has a descriptor |
| Collecting | Yes | No | No | Full root publication and reload |
| Action | Maybe | Yes | No | Full materialization and typed action |
| Effect | Maybe | Yes | Yes | Full materialization plus single-commit protocol |
| Re-entering | Maybe | Yes | Maybe | Full parent publication and re-entry protocol |

Inline tag tests, word moves, guards, checked arithmetic, and checked bump
allocation do not use a runtime helper. A checked bump allocation is inline
only when its reservation proves that it cannot collect or fail after mutation.

A leaf exact helper uses the smallest typed signature and returns an exact
result. If its safe Rust implementation can panic, its `extern "C"` wrapper
catches the panic internally and branches to a descriptor-backed cold action.
No Rust unwind crosses generated frames.

Every other helper accepts `ExecutionState<'run>` at the Rust side of the ABI
and returns a typed runtime action. The catalog declares allocation,
suspension, effect, panic, root, result, and exception behavior. Compiler
admission rejects any call whose descriptor disagrees with the catalog.

A helper roots its private intermediate terms inside the borrowed execution
scope. Before that scope closes, a returned term or exception is written into
the descriptor-declared mutable output. The output then belongs to the
activation root inventory or cold exit. Returning an unrooted temporary word
through a scalar ABI is forbidden.

## `NativeExitRecord`

The current status word and parallel payload fields become one typed cold
record:

```rust
struct NativeExitRecord {
    at: OwnedBoundStatepoint,
    spill: CompactNativeSpill,
    reductions: ReductionLedger,
    interrupt: ObservedInterrupt,
    effect: EffectCheckpoint,
    action: NativeExit,
}

enum NativeExit {
    Return { result: MaterializedValue },
    Yield { resume: ResumePoint },
    Suspend { resume: ResumePoint, wait: OwnedWait },
    Reenter { resume: ResumePoint, call: OwnedBeamCall },
    Raise { exception: MaterializedException },
    Deopt { resume: ResumePoint, reason: DeoptReason },
    Stop { reason: ProcessExitReason },
    Takeover { resume: ResumePoint, reason: TakeoverReason },
}
```

This is a closed enum at one native ABI schema version. Adding an action
requires descriptor generation, verifier, reconstruction, root, differential,
counter, and versioning support in the same functional change.

The record owns its compact spill and code-binding lease. It never contains a
borrowed `ExecutionState`, scheduler-bank pointer, raw native return address,
or reference into thread-local scratch. A consumer validates descriptor,
binding, process, activation, and owner epochs before applying it. Consumption
is single-use.

`Continue` is not a cold exit and does not allocate a record. A helper result
is written only into a descriptor-declared output and reloaded. All other
actions unwind or transfer generated authority before the scheduler acts.

## Exact reductions and interrupts

### Reduction ledger

Each descriptor states how much work is charged for the completed native
prefix and for each outcome of its source operation. The activation accumulates
local charges between statepoints, then publishes one `ReductionLedger`:

```text
entry budget
completed-prefix charge
operation charge by outcome
committed total
next poll condition
```

An instruction is charged once. A pre-operation deopt resumes at the
not-yet-run source instruction after retaining the completed-prefix charge. A
guard or completed pure operation may instead transfer along its exact
descriptor edge. A committed operation resumes after the source instruction
and retains both prefix and operation charge. The production statepoint path
does not replay the complete region from entry to recover state, because that
would duplicate work and can duplicate effects.

Reduction rules derive from the shared BEAM execution semantics, not from
machine instruction counts. An optimization may batch accounting in a machine
register between statepoints, but the published ledger remains exact at every
exit.

### Interrupt observation

An interrupt request is monotonic state owned by the process and scheduler.
The descriptor names whether its site polls, the observed epoch and reason
fields, and the exact resume action. Generated code checks at verified poll
sites and at bounded reduction intervals. A remote request does not mutate an
unpublished register bank.

Once observed, an interrupt is recorded in the statepoint before an exit is
visible. Yield, migration request, code epoch change, debugger activation,
tracing takeover, and process exit remain distinct typed reasons. A later
request cannot make an old exit record appear to have observed it.

Long native loops must have a verifier-proven bound between polls. Static site
presence does not prove dynamic cadence; the runtime counters report executed
polls, work between polls, and reasons observed.

## Single-commit effects

Every externally observable native operation follows:

```text
NotStarted -> Prepared -> Committed -> Resumed
```

- `NotStarted` means the interpreter may execute the source operation.
- `Prepared` means inputs are validated and any private reservation exists,
  but no BEAM-visible effect has occurred. Cancellation or retry must release
  the reservation.
- `Committed` contains a typed receipt from the authority that linearized the
  effect. The source operation must not run again.
- `Resumed` means the record has been consumed at the descriptor's after-effect
  continuation. It prevents duplicate consumption.

Generated code does not perform an effect and then separately guess that it
committed. The owning mailbox, signal, send, timer, resource, or external-I/O
API returns the `CommitReceipt` from its linearization point. Publishing that
receipt and the effect result is one runtime-owned transition. If an API cannot
provide a receipt that distinguishes no effect from one effect, it is not
admitted into generated execution.

A panic or interrupt before commit may raise or retry from the source
instruction after cleanup. A panic or interrupt after commit uses the
after-effect continuation or raises with the committed receipt retained. No
status leaves the phase ambiguous. Fault injection at every transition proves
zero-or-one observable effect.

## Exception reconstruction

Exceptions are actions, not generic deoptimization. A `Raise` record retains:

- class, reason, and stacktrace roots;
- the exact source and subsite that raised;
- the active `catch` or `try` handler and restoration frame, when present;
- every logical X, Y, float, and continuation value required at that edge;
- the reduction ledger and effect checkpoint; and
- the exact module-generation binding used by stacktrace and literal lookup.

Reconstruction installs the same process exception state the interpreter would
have produced at that instruction. It then enters the handler or ordinary
raise path through interpreter-owned control flow. It does not re-run a BIF to
recreate an exception after the BIF may have allocated, consumed input, or
committed an effect.

The independent interpreter differential compares result, exception class and
reason, handler target, stacktrace shape, live registers, stack frames,
reductions, and observable effects. The pinned OTP differential remains the
authority for BEAM-visible behavior.

## Same-process re-entry

A Rust helper, native callback, or eligible async, thread, fiber, service, or
scheduler-native process home may invoke BEAM code in the same process. MFA and
fun targets consume one exact-pid protocol. Re-entry does not create a second
process and cannot acquire a competing `RunLease`. General BEAM execution may
yield, suspend, migrate, raise, or activate tracing, so the parent cannot remain
as a borrowed machine-stack frame, arbitrary Rust stack root, or active native
continuation during the call.

The helper returns `Reenter` rather than recursively dispatching BEAM. A native
home submits the same operation through its exclusive process context. The
parent activation publishes its complete materialization and binding lease,
moves them into a process-owned re-entry continuation or parked native-parent
attachment, unwinds or parks native execution, and releases every borrowed
bank or resident field. The interpreter then establishes the child call
through its ordinary process stack under the same resident authority. If the
child yields or migrates, the parent continuation moves with the process when
its attachment contract permits movement.

On child completion, the runtime:

1. finishes or publishes the child completely;
2. validates the parent process, owner, activation, binding, code, interrupt,
   and observability epochs;
3. consumes the child result or exception through the parent's declared
   output or exceptional edge;
4. reacquires a scheduler-local bank when generated resume remains eligible;
5. reloads the parent descriptor's exact mask; and
6. either enters the generated resume point or materializes an interpreter
   continuation.

No parent raw pointer, `ExecutionState` borrow, active machine frame,
machine-stack root, process-heap borrow, `TermRef`, arbitrary Rust stack root,
or thread-local scratch reference crosses child execution. Arguments, results,
and exceptions use process roots or canonical Fragments. A bounded synchronous
leaf-call optimization may be measured later, but it is not the semantic
re-entry mechanism.

Each begun child has one terminal. Cancellation may unwind through a verified
edge, terminalize the process, or leave the parent parked until completion. It
cannot drop a reply receiver, abandon the child, and resume the same process.
Explicit isolated eval remains the separate helper operation for
kill-the-callee behavior.

The first production vertical rejects re-entering helpers and process-home
apply and proves that rejection. Same-process re-entry is admitted only after
the process-owned parent-continuation protocol, one-mailbox resident handoff,
and forced-GC, yield, migration, exception, cancellation, and takeover tests
exist. This prevents a convenient callback path from silently weakening the
initial proof.

## Yield, suspension, migration, and takeover

### Yield and suspension

A yield or suspension is legal only at a descriptor with a complete
materialization recipe. The runtime converts the published activation into
`SuspendedNativeState`, installs it in the resident process, unwinds the native
frame, and releases the scheduler bank. Collection at the slot boundary then
sees the process-owned spill through the unified root inventory.

A yield is runnable again. A suspension additionally owns a typed wait or trap
whose arguments are detached or rooted according to the normal process
protocol. Neither state retains a future borrowing process memory.

### Migration

Migration begins only after the generated activation is unwound or fully
published into process-owned state. The source scheduler releases its bank and
all local spill owners before `Task` and `Process` become transferable. The
suspended state is `Send`, retains the exact binding lease, and contains no
source-scheduler address.

The destination validates VM identity, PID generation, directory generation,
owner epoch, activation epoch, module generation, code-load epoch, helper
generation, and native ABI. It may:

- acquire a destination-local bank and resume compatible generated text; or
- materialize the descriptor into interpreter state when text is absent,
  stale, disabled, or no longer observable-safe.

Generated resume is an optimization. Interpreter reconstruction is always the
correct migration fallback and is independent of source-scheduler native
state.

### Tracing and debugger takeover

Native admission checks the one observability predicate at entry. Long-running
code also polls its epoch at verified statepoints. When tracing, `save_calls`,
profiling, breakpoints, or debugger authority becomes active, the process exits
through `Takeover` after complete publication.

Takeover reconstructs interpreter state at the exact source continuation and
does not enter the native resume hook. The binding lease remains until
materialization finishes, then native suspended state is retired. Counters
classify takeover separately from deopt, yield, migration, and native resume.

## Panic containment

Compiler construction and finalization already convert recoverable Cranelift
failures and caught finalization panics into typed compiler failure. Runtime
execution needs the same containment at every Rust helper boundary.

- An `extern "C"` helper catches unwind inside the wrapper, before control can
  cross back through generated frames.
- The caught payload is converted into a bounded process failure, normally a
  `{rust_panic, Message}` exception, through a descriptor-declared action.
- The effect checkpoint decides whether the source operation may be retried or
  must continue after a commit.
- Cleanup of private reservations and external manifests is part of the same
  helper contract.
- A helper whose invariants can be left torn by a panic must use a
  prepare-and-commit owner API or remain interpreter-only.

This contains safe Rust panics. It does not claim to recover from memory
corruption, an invalid generated pointer, allocation abort, stack overflow,
explicit abort, or a fault after unsafe invariants have already been violated.
Generated machine faults do not unwind into Rust as process exceptions.

## Code binding and retirement

`TextArtifact` and `CodeBinding` retain the split selected by the runtime
authority protocols and the
[native execution contract](native-execution-contract.md).

- `TextArtifact` owns by value one immutable text map and an optional immutable
  material map after ADR 0044's safe closed-object load and seal. Its closed
  graph and exact ledger cover definition offsets, admitted local direct
  relocations with source-definition `code_size`, source-section extent, and
  mapping-relative text-map bounds for every field, material, descriptor and
  source-map extents, target page size, requested and verified section
  alignments, mapped pages, padding and protections, target and CPU identity,
  compiler flags, exact closed execution product, actual code-affecting helper
  fingerprints, any future selected canonical statepoint fingerprint, and
  typed cache, pipeline, and platform-unwind dispositions.
  ADR 0041's storage owners remain
  transitive admission gates unless lowering later embeds one. Text owns no
  VM-local atom index, generation, literal, import, export, helper pointer,
  dispatch epoch, or process.
- The code server owns module-generation lifecycle and the exact module/literal
  owner. Its committed-generation capability is the only generation key the
  VM-local service accepts.
- The service owns the binding directory. `CodeBinding` owns import, helper,
  dispatch, and epoch material plus leases on the code-server literal owner and
  compatible text; it owns neither the generation nor literal storage.
- An active activation or suspended continuation owns each `CodeBindingLease`
  that pins the binding for helpers, exit records, and re-entry parents.

A running bound statepoint is always a borrow of `(CodeBindingLease,
descriptor ordinal)`, and a cold one owns that pair. A raw native address is
never sufficient provenance. The existing publication shape that retains an
exact binding with a target is useful foundation; a global raw address registry
and indefinite graveyard are not the final reclamation protocol.

Platform unwind registration is a different lifetime from DREAM's semantic
unwind. `LegacyOwningAbi12` initially has the typed artifact disposition
`NotRegisteredForProduct`; that value does not remove BEAM unwind, exception,
deoptimization, or statepoint requirements. If a later product registers a
host unwind table, `TextArtifact` owns its independent bytes and registration
guard, deregisters after the last binding and text lease, and unmaps only
afterwards. A module-borrowed table or compiler flag cannot certify that order.

Raw source and artifact digests identify VM-neutral inputs, never a committed
generation. The code server issues an exact durable capability only after its
complete commit transaction. The service alone mints a late non-cloneable
`BindingOpen` from that capability and consumes it once to publish a complete
binding after exact product, lifecycle, route, and provider-prefix
revalidation. Current and old receive separate service bindings even when they
lease the same text.

ADR 0044's P1 safe closed-object loading, P2 artifact seal, P3 bounded VM-local
store, and P4 capability-keyed service directory may be proved while
unreachable. They do not prolong or replace the legacy product. Slice 5b first
deletes `LegacyPerHookBindingV1` production admission and makes all generated
routes interpreter-only. After C1, completed C3 with production `RunLease`, and
minimum C5, ADR 0050 opens only the proved narrow new product. Every excluded
route remains structurally interpreter-only.

Purge of the later product proceeds in this order:

1. have the code server prevent new callable entries and close the exact
   generation capability;
2. have the service close the keyed binding and wait for active generated
   activations and borrowed execution states;
3. materialize or wait for suspended continuations and re-entry parents;
4. wait for exit records and activation- or continuation-owned binding leases;
5. retire the service binding without taking generation or literal ownership;
   and
6. reclaim text only after every compatible binding and active text lease is
   gone.

A late compilation may populate an artifact cache but cannot publish over a
newer module generation. Local continuation in old code keeps its old binding;
external and dynamic calls resolve through current VM-local dispatch according
to normal code-generation semantics.

## Shared AOT and JIT compiler contract

AOT and JIT share the semantic parts of native execution:

- `CompilerExecutionIr` and its exact binding to `DreamModule`;
- source, subsite, control-edge, effect, and liveness facts;
- statepoint descriptor construction and schema;
- logical liveness and materialization analysis;
- the versioned helper catalog and effect classes;
- the admission verifier and negative tests;
- lowering decisions and diagnostic identities; and
- source-to-CLIF-to-machine inspection artifacts and counter keys.

They do not merge ownership that has different lifetimes:

- JIT hotness, compile scheduling, scheduler-local caches, and dynamic
  publication remain JIT policy.
- AOT object layout, relocation, serialization, manifest validation, and load
  policy remain AOT concerns.
- JIT and AOT may emit different final bytes because relocation model, call
  distance, target features, and publication context differ.
- A `TextArtifact` is VM-neutral in either mode; a `CodeBinding` is always
  VM-generation local.

The AOT product remains a private measurement and analysis surface unless its
separate product gates reopen. It can help JIT work before it becomes a public
runtime feature by producing stable, repeatable compiler artifacts for the
same execution IR and statepoint schema.

### Closed pre-term audit packet

The first statepoint compiler integration is an owned diagnostic packet, not a
runtime descriptor or admission result. The selected V1 shape is conceptually:

```rust
struct BackendDataflowAuditPacketV1 {
    version: BackendDataflowAuditPacketVersion,
    source: FunctionSourceIdentity,
    observation: BackendDataflowObservation,
    sites: Vec<BackendDataflowSiteRoots>,
    rejection: BackendDataflowAuditRejectionV1,
}
```

This is normative pseudocode for the contract to implement. The packet version
is independent of `StatepointSchemaVersion`: it versions the meaning and
ordering of diagnostic fields, root rows, counters, bounds, and typed failures.
A change to any of those meanings requires a packet-version decision even when
the static descriptor schema is unchanged.

The packet has these ownership and resource rules:

- construction borrows one exact, already-bound `CompilerExecutionIr`, but the
  returned packet owns its function identity, site identities, roots,
  observation, and rejection;
- sites follow canonical source and subsite order, roots within one site follow
  X-then-Y order;
- the rejection retains its typed failure class, one canonical primary blocker
  or terminal resource error, and the count of later blockers omitted from the
  owned packet;
- the existing 100-million-work-unit and 256-MiB producer limits cover the
  complete liveness pass, returned site owners and roots, verifier-only partial
  evidence, and their simultaneous allocator-visible capacities;
- checked arithmetic and fallible reservation precede every packet-owned
  growth, while unavailable allocator headers and rounding remain explicitly
  unavailable;
- every return is a typed rejection, including the defensive case in which
  the intentionally incomplete evidence unexpectedly satisfies the static
  verifier; and
- no returned field can carry a certificate, native entry, artifact
  registration, cache key, dispatch target, VM binding, publication token, or
  runtime selection.

The packet attaches only at the opt-in stopped-boundary observation seam. A
caller first binds the execution overlay to the exact `DreamModule`, then asks
the same `NativeDiagnosticBatch` packet builder to join either a live-JIT or
object-AOT definition observation with this audit. Both products use the same
backend-neutral producer and packet version. Target-specific definition bytes,
locations, and producer dimensions may differ; the source identity, statepoint
sites, logical roots, structural counters, and rejection must agree for the
same execution overlay.

This pre-term seam does not run from ordinary compiler entry points. It does
not enter an object manifest or persistent cache, and it does not change
generated code, current native admission, scheduler roots, or runtime
publication. Its purpose is to prove that the shared producer can cross the
real live and static compiler observation boundary before production
`ExecutionWord`, Fragment, register-bank, spill, and runtime-binding
authorities exist.

## Generated-code analysis path

The compiler must retain one navigable identity chain:

```text
raw BEAM digest and MFA
  -> FunctionSourceIdentity
  -> InstructionSource and InstructionSubsite
  -> CompilerExecutionIr node and StatepointId
  -> lowering decision and CLIF source location
  -> VCode and post-allocation locations when available
  -> machine offset range, calls, stack maps, and disassembly
  -> dynamic counters keyed by binding and statepoint
```

The artifact records semantic decisions separately from target products.
Source, execution IR, descriptor masks, helper classes, and admitted actions
should remain comparable across compiler versions. VCode, register assignment,
machine offsets, disassembly, and stack-map layout are valid only for the exact
compiler version, target, CPU features, flags, and relocation mode that
produced them.

For each definition, inspection reports:

- source instructions and subsites;
- semantic uses, definitions, effects, actions, and root inputs;
- derived root, materialization, synchronization, and reload masks;
- CLIF blocks, instructions, calls, stores, loads, branches, traps, and source
  mappings;
- VCode and physical locations when the pinned backend exposes them;
- machine-code ranges, disassembly, helper callsites, return sites, stack maps,
  and code size;
- descriptor and binding metadata bytes; and
- dynamic entries, statepoint hits, helper outcomes, effects, exits, spills,
  reloads, root rewrites, and resume classes.

Static emission counts never stand in for dynamic frequency. A missing
post-allocation register assignment remains "unavailable," not zero. AOT
artifacts can make a source shape easier to inspect and reproduce, but they do
not prove that the JIT executes it frequently.

The purpose is to find DREAM's own expensive generated sequences and boundary
traffic. There is no requirement to reproduce or compare C BEAM assembly
instruction for instruction. C BEAM and the independent interpreter remain
semantic and performance references. DREAM may use a different Rust-friendly
representation and exploit stronger type facts as long as BEAM-visible
behavior is identical and measured performance improves.

## Admission verifier

Native execution is fail-closed. The verifier produces a typed admission
certificate for one definition and exact binding. No certificate means
interpreter execution.

### Semantic completeness

The verifier requires:

1. exact raw-BEAM semantic identity, function identity, canonical range, and
   instruction sequence;
2. complete reachability and structural state for every reachable instruction;
3. no unresolved outcome proof on an admitted path;
4. every explicit and implicit term and float-register use and definition;
5. every normal, guard-fail, exceptional, call, tail-call, return,
   suspension, and effect edge;
6. exact frame, handler state, and actions at every source and subsite; and
7. compiler-resolved liveness for every `BackendDataflow` root input.

An unsupported or ambiguous fact rejects the definition. The backend does not
reconstruct missing BEAM semantics from an opcode name.

The first shared producer now resolves item 7 only at whole-instruction input
sites. It runs a bounded deterministic backward fixed-point over the exact
`CompilerExecutionIr` actions and reports sparse X-then-Y roots. It is a shadow
audit with no live JIT or static AOT invocation. Its narrow partial evidence is
always passed to the complete verifier with every later compiler evidence
family absent, so this slice can return only a typed rejection. That boundary
collects real coverage without creating a second admission path.
Its work bound covers every producer-owned unbounded scan, search, sort,
fixed-point iteration, and packaging pass. Logical payload is preflighted
before allocation. The enforced memory peak then charges allocator-visible
collection capacity after each successful reservation, remains monotonic, and
separates transient frame-mapping closure and fixed analysis storage from the
later verifier-only partial-result phase. Current retained storage drops at
real owner-drop boundaries without reducing the recorded peak. Vector-backed
outputs retain exposed capacity across those boundaries, avoiding an
infallible shrink allocation.

### Descriptor invariants

For each reachable statepoint and native exit, the verifier proves:

- one unique source and subsite identity;
- one canonical location for each materialized value;
- term type, mutability, alignment, bounds, and lifetime for every root;
- `roots`, `materialize`, `sync_in`, `sync_out`, and `reload` relations;
- no movable interior pointer live across a collecting operation;
- exact X, Y, float, frame, continuation, and handler transfer;
- exact reduction charge and bounded interrupt-poll coverage;
- exhaustive helper results and typed actions;
- pre-commit and post-commit resume positions for every effect;
- complete exception roots and reconstruction; and
- compact stopped storage with no scheduler or machine-stack address.

Literal, helper result, BIF result, call return, mailbox result, exception, and
arbitrary entry argument paths are all term sources. Admission cannot infer
representation safety from the opcode family being compiled.

### Lowering audit

The compiler retains enough CLIF and finalized metadata to check that:

- every emitted runtime call names a catalog helper and descriptor;
- publication stores dominate a collecting or exit-capable call;
- the `Continue` reloads postdominate that call on every continuing edge;
- every generated return or side exit selects one descriptor action;
- no direct status return bypasses typed exit construction;
- source mappings cover emitted semantic work or classify compiler scaffolding
  explicitly;
- descriptor IDs and stack-slot keys survive the expected transformations;
- any retained Cranelift stack map exactly matches its descriptor roots; and
- compiler verification or finalization failure prevents publication.

This is an emission audit, not a claim to formally verify arbitrary machine
instructions. Independent execution tests remain required. A machine artifact
that lacks the metadata needed for the audit is not admitted.

### Binding and runtime admission

Entry validates:

- VM and exact module generation;
- code-load, helper-table, and literal generations;
- root-inventory schema version;
- term representation, heap, statepoint schema, and native ABI versions;
- current observability and debugger authority;
- run-lease, resident-owner, PID, and activation epochs;
- text target and CPU compatibility; and
- the per-definition admission certificate.

The representation-global native gate remains closed until the complete first
vertical passes. Once opened, only certified definitions enter native code.
The global gate protects representation-wide invariants; the definition gate
protects per-CFG proofs. Neither replaces the other.

## Contract closure and smallest production vertical

Two contract-closure slices precede generated admission.

The smallest pre-term slice implements the V1 rejection-only audit packet at
the opt-in current-native observation seam. One real `.beam` definition already
admitted by the unchanged current-native path must make the live-JIT and
object-AOT products report identical canonical audit rows. The real
`try_catch_test:catch_throw/1`
producer fixture separately pins sparse roots, frame restore, and
collector-safe `catch_end` sites without requiring that unsupported function
to emit native text. Focused failure injection must prove the work and capacity
limits return typed rejection without partial admission. Existing native
entry, completion, resume, cache, and publication counters must remain
unchanged. This slice neither needs nor defines `ExecutionWord` or `Fragment`
storage.

The first post-term slice begins only after ADR 0041's term and storage
authorities exist in production. It promotes one production scheduler
`RunLease`, lends one scheduler-local execution-word X bank plus one exact
activation spill, and routes one collecting helper through a borrowed
`ExecutionState`. Its dynamic native segment enters ADR 0041's root authority
under that same lease. A forced moving collection rewrites the published roots
and the harness reloads them. External words and later typed exits retain their
exact selected storage owners rather than forming a parallel native owner or
root authority. The representation-global and per-definition native gates
remain closed, the helper is reached only through the non-executing fixture
harness, and no `JitFrame` status is treated as proof. Typed exits, effects,
suspension, re-entry, and generated publication follow in the production
vertical.

The vertical is deliberately narrow in compiled scope and broad in boundary
coverage. It re-enables one direct `gen_server` request and reply path under
the migrated list-and-tuple term kernel, backed by a small real-BEAM fixture
module and one exact Rust helper. It is not a synthetic term microkernel or a
native-only mock.

Scenario variants through that same server path collectively force:

- arbitrary term arguments held in X and Y across a helper call;
- a migrated list and tuple graph that moves during forced collection;
- an exact-generation literal;
- a Rust helper that returns an arbitrary term through the exact boundary;
- normal return;
- a guard/type miss that deoptimizes at the exact instruction;
- a raised exception with and without an active handler;
- reduction exhaustion and yield;
- an owned suspension and resume;
- a single-commit process effect;
- send, receive, wait, and reply ordering;
- scheduler migration while stopped; and
- tracing or debugger takeover before resume.

The fixture may use several exported functions and request variants so each
outcome stays small and auditable. "One vertical" means one end-to-end process
transaction, schema, Rust helper boundary, binding, reconstruction path, and
admission gate, not one giant BEAM function.

Implementation order within the vertical is:

1. Build descriptor generation and the verifier while the global execution
   gate remains closed. Retain diagnostic artifacts for every fixture
   definition.
2. Introduce the scheduler-local running bank and exact activation spill behind
   the new private native ABI. Do not widen resident process X storage to
   1,024 terms.
3. Route one collecting helper through borrowed `ExecutionState`, the unified
   root inventory, forced movement, exact reload, and `Continue`.
4. Replace numeric statuses for the fixture with typed return, yield, suspend,
   raise, deopt, stop, and takeover records. Keep all other definitions on the
   interpreter.
5. Add effect receipts, reduction ledgers, interrupt observations, exception
   reconstruction, and exact code-binding leases.
6. Exercise migration and tracing takeover from process-owned suspended state.
   Re-entry remains rejected in this first vertical.
7. Open the representation-global gate only for the exact feature and schema
   combination, then enable each fixture definition only through its admission
   certificate.
8. Compare against the independent interpreter and pinned OTP, measure dynamic
   structural counters, and run the density packet before expanding admitted
   compiler coverage.

The interpreter oracle must execute from `DreamModule` and process state, not
from generated descriptors or reconstructed expected values. Otherwise the
same metadata bug could bless both sides.

## Required validation matrix

### Root and moving-GC proof

For every descriptor that can collect:

- make every listed root the sole path to a distinct nested object;
- force movement, not merely a trace with stable addresses;
- rewrite every root slot and verify generated reload observes the new word;
- poison every unlisted bank and spill slot with a non-root sentinel;
- poison dead logical values and prove they are neither traced nor reloaded;
- exercise mutable roots from entry arguments, Y frames, helper returns, call
  returns, exceptions, pending actions, and continuations;
- keep descriptor-known literals live through their binding while attempting
  generation retirement, and keep dynamic external terms live through mutable
  root classification while attempting attachment and manifest retirement;
- mutate each descriptor in tests by omitting or mistyping one required root
  and require verifier rejection; and
- repeat through the safe reference collector and production moving backend.

Tests must detect stale moved words before dereference. They must not depend on
undefined behavior or a lucky use-after-free crash to reveal a missing root.

### Every action

Force each declared action at every compatible site:

- `Continue` reloads exact rewritten roots and helper results;
- `Return` delivers the exact result and charge;
- `Yield` parks at the exact resume point without replay;
- `Suspend` owns all wait and continuation state;
- `Reenter` unwinds the parent into process-owned state before child dispatch;
- `Raise` reconstructs handler and stacktrace state;
- `Deopt` resumes at the exact before-site or semantic edge;
- `Stop` releases process and binding state exactly once; and
- `Takeover` enters the interpreter without a native-resume event.

An injected undeclared helper result must be rejected rather than coerced into
a generic status.

### Effects, panic, and failure injection

Inject failure:

- before preparation;
- after preparation but before commit;
- at the owning API's commit point;
- immediately after commit;
- while constructing the normal result;
- while constructing an exception; and
- while consuming the exit record.

The observable effect count is zero before commit and one after commit. Cleanup
and manifest leases release once. Panics are converted inside the helper ABI
and follow the same phase rule. Compiler poison, helper-table mismatch, binding
retirement, and malformed descriptor input fail to interpreter or typed process
failure without publishing partial native state.

### Re-entry, migration, takeover, and code lifetime

The initial re-entry test proves that a re-entering helper cannot receive an
admission certificate. The follow-on protocol must force GC in the nested
execution and verify the parent's roots before re-entry is enabled.

Migration tests stop at every suspend-capable descriptor, transfer across
schedulers, and cover destination text present, absent, stale, and disabled.
Tracing and debugger authority activate while a process is parked and while it
is running toward its next poll. Both reconstruct exact interpreter state.

Code tests reload and purge a module while activations are running, inside a
helper, parked, migrating, retained as an exit record, and holding a literal.
Text and bindings reclaim only after their exact leases reach zero.

### Differential proof

The independent interpreter differential compares:

- result or exception;
- complete live logical registers and frame state;
- mailbox and signal effects and ordering;
- reductions and yield points;
- process exit state;
- suspended and resumed continuation results; and
- literal and code-generation behavior across reload.

Real `.beam` fixtures compiled with the pinned toolchain are mandatory. OTP is
the external oracle for BEAM-visible behavior. A generated-code-only unit test
is useful for ABI details but cannot close the vertical.

## Counter-first performance and memory evidence

Structural counters are the default feedback loop and may run on a loaded host.
Wall-clock and hardware-counter baselines wait until accumulated changes make a
new quiet-host comparison worthwhile. Cgroups are not part of the test or
measurement contract.

Dynamic counters include:

- entry attempts, admissions, rejection reasons, completions, and compiler
  failures;
- statepoint hits by source, subsite, reason, and descriptor;
- root, materialization, synchronization, spill, reload, and recompute words;
- collections and roots actually rewritten;
- helper calls and typed outcomes by helper class;
- effect preparations, commits, receipts, resumes, cancellations, and
  conservation failures;
- reductions charged, polls executed, maximum work between polls, and
  interrupt reasons;
- return, yield, suspend, raise, deopt, stop, takeover, migration, and re-entry
  outcomes;
- scheduler-bank acquisition, reuse, release, extent, and identity rejection;
- compact spill bytes created, retained, migrated, restored, and discarded;
- active, suspended, exit-record, binding, and text leases; and
- native code, descriptor, source-map, binding, literal, and stack-map bytes.

Every packet fixes its logical-work denominator, reset point, readiness point,
terminal snapshot, topology, and aggregation rule. Attempts and classified
outcomes conserve. Static statepoint count and dynamic hit count remain
separate.

Memory evidence includes at least 10,000-process and 100,000-process cases:

- interpreter-only processes, which must not pay a native fixed-home payload;
- processes that entered and completed native code;
- yielded or suspended native processes at small and high logical X extents;
- migrated suspended processes;
- one and many VMs sharing eligible text but retaining separate bindings;
- scheduler-local bank and spill-pool controls by scheduler count; and
- metadata density for small definitions with many statepoints.

Report requested payload, Rust owner size, allocator capacity, retained bytes,
resident bytes, and unavailable quantities separately. The target comparison
deletes the current X vector and native scratch structures it replaces; an
additive prototype must also report its temporary double-storage cost. The
architecture is not complete if correctness is excellent but a stopped process
retains an 8 KiB native frame or per-statepoint metadata dominates small code.

## Selected architecture, policy, and blockers

### Selected architecture

- one copyable, non-owning term word and one moving process heap across
  interpreter, helpers, AOT, and JIT;
- one process `RunLease` and scheduler-local running register authority;
- descriptor-verified explicit publication as the first root mechanism;
- exact writable root slots, exact materialization, synchronization, and
  reload masks;
- compact process-owned state for every stopped native activation;
- borrowed `ExecutionState<'run>` for runtime operations;
- one typed `NativeExitRecord` and exhaustive actions;
- single-commit effects, exact reductions, and monotonic interrupt observation;
- exact source/subsite identity plus VM-generation-local binding leases;
- full publication before same-process re-entry, migration, or takeover;
- one exact-pid MFA and fun re-entry protocol for every eligible native home,
  with the native parent parked inside the same resident;
- no Rust unwind through generated frames; and
- one shared compiler semantic and inspection contract for AOT and JIT.

### Tunable policy

- scheduler-bank extent and growth within the verified logical maximum;
- activation-spill inline capacity, size classes, pooling, and remote return;
- dense versus sparse compact-spill encoding;
- statepoint placement beyond mandatory semantic boundaries;
- which proven GC-only calls may use Cranelift stack maps as a hybrid;
- reload versus pure recomputation for non-root values;
- interrupt-poll interval within the verified fairness bound;
- code, descriptor, and source-map compression;
- AOT and JIT optimization levels and target-specific lowering; and
- artifact-cache and retirement thresholds after exact leases exist.

Policy is selected by dynamic counters and production-shaped memory packets.
It cannot change descriptor semantics or introduce a second term kernel.

### Production blockers

- the migrated term word, compacting heap, and unified root inventory are not
  yet the unconditional production kernel;
- the static schema precursor has a rejection-only logical-register liveness
  producer for whole-instruction `BackendDataflow`, but no live or static
  compiler invocation, compiler-created dynamic-term liveness, allocation,
  synchronization, action-reconstruction, reduction, or interrupt-policy
  producer;
- single-commit effects have no exact phase, commit-receipt, or resume-policy
  producer and therefore receive a typed schema blocker;
- forward-looking folded UTF commands inside `bs_match` have no pinned OTP 29
  command-local action proof and therefore remain typed unresolved outcomes;
- every allocating `bs_match` command lacks independent match-context type and
  whole-frame Y-initialization proof, `get_tail` lacks the concrete context tail
  unit, and nonzero-live commands additionally lack initialized-X-prefix proof;
- `catch_end` site publication depends on collector safety: an exception path
  with any unknown restored Y slot remains typed unresolved, while a proven-safe
  path retains both sites but still lacks the later compiler evidence above;
- static word extents and resident-slot compatibility do not prove runtime
  allocation, base alignment, lifetime, binding-relative literal leasing, or
  publication ordering;
- no runtime-bound production `StatepointDescriptor`, `ExecutionState<'run>`,
  typed exit, or compact suspended-spill implementation exists;
- current helpers do not all have exact effect classes or panic containment;
- same-process re-entry lacks the process-owned parent continuation,
  one-mailbox native-parent attachment, exact cancellation terminal, and
  generated-or-interpreter resume protocol;
- migration has not carried descriptor-bound native state across schedulers;
- active and suspended binding leases do not yet replace raw-address recovery
  and graveyard retention completely;
- finalized lowering metadata has not yet been audited against descriptors;
  and
- the complete forced-GC, poisoned-root, exit, effect, differential, and
  10K/100K density matrix has not passed.

These are real blockers, not reasons to reopen the root-mechanism tournament.
A blocker may reveal that the selected mechanism cannot satisfy its contract;
that evidence would reopen the decision. Implementation inconvenience alone
does not.

## Current bridge ledger

The current runtime contains production bridges that keep the shipped native
path correct under its narrower contract and proof-only bridges that test the
selected replacement. Neither class is the final statepoint authority. This
ledger gives each bridge one owner and one deletion boundary.

| Bridge | Current authority and owner | Deletion or promotion prerequisite | Multi-VM and density risk |
| --- | --- | --- | --- |
| `JitFrame` raw fields and numeric native statuses | Production under `unsafe-jit`; `dreamvm-jit-cranelift` owns the frame ABI and conversion | Replace only after every admitted action constructs a descriptor-backed `NativeExitRecord` and the differential covers return, yield, suspend, raise, deopt, stop, and takeover | Each active call carries the concrete frame and raw service pointers; parallel VMs and nested entry multiply the call-scoped state |
| `LeafJitOutcome` and scheduler-visible `InterpError`/`DispatchStep` conversion | Production; `dreamvm-interp` joins generated outcomes back to interpreter and scheduler vocabulary | Delete native-specific variants after the scheduler consumes one typed exit vocabulary and ordinary interpreter outcomes remain independent | Parallel conversion paths can drift in exception, reduction, and resume semantics; extra owned payloads increase cold-exit cost |
| `UnwoundFrame`, `NativeRecursionYieldState`, and `NativeRecursionContinuation` | Production; `dreamvm-interp` owns reconstruction. `UnwoundFrame` is term-bearing transient state with `Vec<Term>`. The parked continuation instead contains no process-heap term words: it owns scalar cursors, a `Vec<usize>` continuation stack, and module and site `Arc`s. | Replace after compact process-owned state survives moving GC, yield, migration, exception, code reload, and takeover with an exact binding lease | Parked metadata and owned Y vectors scale per activation; exact module and site `Arc`s preserve safety but add stopped-process density |
| Staged `ApplyFunRequested` plus residual synchronous `apply_fun` recursion | Production; `dreamvm-interp` and `dreamvm-sched` split higher-order re-entry | Delete the synchronous bridge after every same-process callback moves a complete parent into process-owned re-entry state before child dispatch | Residual Rust-stack depth is scheduler-thread state and cannot migrate; staged continuation fields add another stopped-state shape |
| `ProcessStatus`, boxed `ResidentBody`, and `Task<ProcessImpl>` under `RunLease` | Production; `dreamvm-process` owns lifecycle semantics and `dreamvm-sched::ResidentStore` owns joined residency, execution, and run-lane membership | Extend the lease only when descriptor-backed native activation can preserve admission, schedule-out, migration, and teardown under the same consuming authority | The joined owner removes split-map authority, but native activation still needs exact roots and quiescence before it can remain live across a boundary |
| Full allocated X/Y root traversal plus `NativeStatepointRootAuthority` proving zero external native roots | Production; `dreamvm-sched::RootInventory` and `dreamvm-interp` own the proof | Change the zero only after a descriptor-backed dynamic scope contributes exact writable bank and spill slots under `RunLease` and forced movement passes | Native entry can retain a 1,024-word X payload per process, and full allocated extents increase root-scan work |
| Pre-GC detachment of scheduler return, exception, and staged-apply values | Production; `dreamvm-sched` protects values that escaped the current root inventory | Delete after typed exit and result owners are process-resident or contribute sealed dynamic root segments until transfer completes | Detachment can clone graphs or allocate fragments at every boundary; parallel VMs multiply temporary owners |
| Pending-trap publication and candidate polling | Production; `dreamvm-process` owns the future and index, `dreamvm-sched` owns polling and resume | Retain the readiness index, but delete the native conversion bridge when typed `Suspend { wait }` publishes through the same owner without a second wait protocol | One future and publication entry scale with each parked process; a full-resident fallback would be prohibitive at high process counts |
| Signals, trap candidates, `CodeLoadEpoch`, and the conservative world-quiet check | Production across interpreter, `ProcessState`, `ResidentStore`, scheduler, and JIT; the raw `FastResumeProbe` is deleted and the scheduler-only check returns false | Re-enable inline continuation only after one monotonic interrupt state and descriptor policy prove bounded polls, exact Store selection, and typed observed reasons | Sparse native polls can delay ordinary scheduler work; reintroducing a broad scheduler alias would violate lease exclusivity |
| `LegacyPerHookBindingV1`: per-hook `JitCache`, `CompiledFunction`, legacy context binding, `PublishedNativeTarget`, retained-static binding, and dispatch slots | Production only in the current pre-5b era; `dreamvm-jit-cranelift` owns dynamic and retained-static publication | Slice 5b deletes every production admission and invocation route, leaving only stale-tag rejection. Later ADR 0050 opens a narrow new default-off service product after C1, completed C3 with `RunLease`, and minimum C5; it does not convert every legacy route | Scheduler threads duplicate compiled text and caches; each compiler reserves a large code arena, and sequential VMs retain one thread's arena until hook teardown |
| Process-global artifact-key-v2 catalog followed by scheduler-local retained binding | Production but private AOT only in the current pre-5b product; `dreamvm-native-code` owns exact-product registration identity, while `dreamvm-jit-cranelift` owns the legacy catalog, binding, and execution | Slice 5b makes the route incapable of publication. A later AOT product needs conforming text ownership and enters the same VM-local service directory from an exact code-server capability; it cannot revive linked raw entry authority | One linked inventory is process-global while legacy bindings duplicate per scheduler and VM; interleaved VMs can repeatedly rebuild exact contexts |
| Raw-address binding registry and retired-code graveyard | Production compatibility backstops; `dreamvm-jit-cranelift` owns both | Delete after move-only active-frame, helper, exit-record, re-entry, and suspended binding leases make purge quiescence exact | The address registry is global rather than VM-keyed, and graveyard retention is coarse under reload-heavy or multi-VM workloads |
| Thread-local `JitScratch` plus lazy process X widening | Production; `dreamvm-jit-cranelift` and `dreamvm-interp` own the temporary homes | Delete after the scheduler bank and exact activation spill cover every continuing and exiting path | A native process retains about 8 KiB of X payload; each nested scratch depth requests about 2 KiB of Y homes and 64 KiB of continuation words |
| Historical run-transfer lease evidence and code-lifetime tournament leases and binding tables | The compiled resident-transfer shadow is deleted; production resident execution uses `resident_store::RunLease`, while code-lifetime models remain isolated | Retain the historical report only; delete or rebase live code-lifetime shadows after their purge question is settled | Reintroducing proof structures beside production owners would create additive metadata and misleading duplicate authority |
| Crate-private backend-dataflow audit result | Proof-only precursor; `dreamvm-native-statepoint` owns bounded liveness and rejection | Replace the private shape with `BackendDataflowAuditPacketV1` at the shared observation seam; retain rejection until every later evidence family and runtime owner exists | One function may consume the bounded 256-MiB analysis budget, and the current `FunctionFacts` plus execution-overlay duplication raises compiler peak memory and small-function metadata density |

## State to delete as the kernel lands

The migration is incomplete while old and new authorities coexist on admitted
production paths. The integrated kernel removes or retires:

- per-process lazy widening to the 1,024-word JIT X payload;
- `JitFrame` status and parallel payload fields superseded by typed actions;
- overlapping `LeafJitOutcome` native reconstruction variants;
- bespoke `UnwoundFrame` and `NativeRecursionYieldState` protocols where the
  descriptor and compact spill carry the same authority;
- thread-local deopt and bail signals used as hidden outcome channels;
- whole-region replay for admitted production statepoint definitions;
- helper access to unmasked raw process fields;
- any assumption that owning `Term` clones compensate for missing roots;
- raw-address lookup as the source of a statepoint's binding; and
- indefinite code graveyards once exact active and suspended leases govern
  reclamation.

Temporary adapters may exist while the global native gate remains closed. A
commit that opens admission for migrated terms cannot route an admitted
definition through both reconstruction systems.

## Completion criteria

RA-6 is complete only when:

1. the descriptor schema, helper catalog, verifier, and binding provenance are
   shared by AOT and JIT lowering;
2. the first real-BEAM vertical runs arbitrary migrated inputs through forced
   moving GC, helper return, literal, exception, every exit, migration, and
   takeover paths;
3. exact effects, reductions, interrupts, and code lifetime conserve under
   fault injection;
4. same-process MFA and fun re-entry from every supported native home survives
   child collection, yield, migration, exception, cancellation, and tracing
   takeover without retaining a parent machine frame or second mailbox;
5. the independent interpreter and pinned OTP differentials pass;
6. generated-code artifacts connect source and subsite through CLIF, VCode when
   available, machine ranges, disassembly, metadata, and dynamic counters;
7. 10K and 100K process packets show compact stopped state and bounded shared
   metadata without a per-process 1,024-word floor;
8. the representation-global gate and per-definition admission fail closed;
9. the obsolete parallel status, spill, replay, and lifetime authorities are
   deleted from the admitted path; and
10. focused checks, full preflight at the integration checkpoint, and the
   required unsafe-feature evidence pass before generated execution is enabled
   by default.

Passing the vertical authorizes expanding compiler coverage through the same
verifier. It does not by itself make AOT public, prove a boot-time advantage,
select a Cranelift stack-map hybrid, or establish final JIT speed. It creates
the trustworthy state and inspection seam needed to make those performance
questions answerable.
