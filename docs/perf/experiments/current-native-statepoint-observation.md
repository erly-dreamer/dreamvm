# Current-native statepoint observation

- **Lever**: Attribute current JIT code shape, semantic statepoints, register
  publication, code lifetime, and the first logical liveness producer.
- **Status**: Retained current-control and rejection-only producer packet.
- **Scope**: Diagnostic compilation, focused runtime observation, and shadow
  compiler liveness only.
- **Decision**: Keep the packet as the current-mechanism control. Do not treat
  its home-based frame ABI as the target design.

## Question

The RA-6 tournaments need a factual description of where the current native
path spends static code and where BEAM semantics require statepoints. Existing
diagnostics retain CLIF and machine bytes, and the runtime boundary probe
retains actual selected entries and outcomes. Neither previously produced one
compact, source-bound view of:

- semantic statepoint reasons, instruction subsites, and root contracts;
- emitted blocks, instructions, helper callsites, memory operations, reduction
  work, returns, traps, and frame writes;
- lattice-home and exit-state publication sites with word counts;
- native boundary layout sizes and completed machine bytes; and
- quantities which cannot be measured exactly at the available Cranelift seam.

The packet answers that static question without creating the future
`StatepointDescriptor`, `ExecutionState`, or `NativeExitRecord` contracts.

## Denominators

Three observations compose by exact source and definition identity, but their
counts are not interchangeable:

| Observation | Denominator | Meaning |
| --- | --- | --- |
| `JitCurrentNativeObservationPacket` | One selected diagnostic definition and its CLIF | Static emitted sites and exact compiled-buffer bytes |
| `NativeBoundarySnapshot` | Actual selected native entries and runtime phases | Dynamically executed entry and outcome events |
| `JitCodeObservationSnapshot` | Compile jobs, compiler owners, bindings, and code lifetime | Compilation work and retained or reclaimed ownership |

A static helper callsite is not a helper execution. The current five-word
generic helper ABI has no complete dynamic wrapper probe, so the packet marks
dynamic helper invocation counts unavailable. A focused
`NativeBoundaryProbe` may still report the exact runtime phases already in its
selector, but those observations remain in the dynamic denominator.

## Capture seam

`NativeDiagnosticBatch::current_native_observation_packet` is available only
with `test-observability`. It binds a caller-supplied
`CompilerExecutionIr` back to the exact `DreamModule`, rejects a selected
function mismatch, and preserves every semantic `ExecutionStatepoint`
unchanged. The current Cranelift function is inspected after
`define_function` completes and before its context is cleared. The completed
machine-code buffer supplies exact text bytes; the unoptimized CLIF supplied to
the backend supplies exact static operation counts.

Helper callsites are recorded at the single typed `emit_helper_call` funnel.
Publication sites are recorded where lowering actually emits lattice X-home
stores, current-frame or tail-unwind materialization, typed-recursion resume
state, and process-exit state. Constant X and Y word counts remain exact.
`None` means the emitted site carries a runtime count, not zero.

The normal compiler path passes no observer and allocates none of this packet
state. A valid capture is read only after diagnostic compilation stops.

## Initial fixed-function evidence

The retained integration test captures three real BEAM functions with Cranelift
0.133.1 on the supported x86_64 Linux host profile. Machine bytes and
frame-to-FP offsets are target products and must be recaptured after a compiler
or code-generation change. The logical statepoints and CLIF counts are exact
for the pinned fixtures and current lowering.

| Quantity | `jit_bitmatch:sum32/2` | `lattice_loop:run/2` | `subsys_counters:add_loop/2` |
| --- | ---: | ---: | ---: |
| Canonical execution instructions | 10 | 12 | 17 |
| Reachable execution instructions | 10 | 12 | 17 |
| Semantic statepoints | 5 | 5 | 4 |
| Unresolved semantic outcomes | 3 | 0 | 0 |
| Emitted entry definitions | 1 | 1 | 1 |
| CLIF blocks | 22 | 32 | 22 |
| CLIF instructions | 175 | 204 | 232 |
| Source-attributed CLIF instructions | 175 | 204 | 232 |
| Unattributed CLIF instructions | 0 | 0 | 0 |
| Completed machine bytes | 680 | 928 | 968 |
| Typed helper callsites | 5 | 4 | 12 |
| Semantic guard decisions | 5 | 3 | 1 |
| Semantic exit decisions | 5 | 5 | 3 |
| Direct native calls | 0 | 0 | 0 |
| Indirect CLIF calls | 5 | 4 | 12 |
| Other indirect calls | 0 | 0 | 0 |
| Memory-read instructions | 41 | 39 | 71 |
| Memory-write instructions | 14 | 17 | 18 |
| Reduction-attributed instructions | 36 | 40 | 56 |
| Independent interrupt checks | 0 | 0 | 0 |
| CLIF return sites | 3 | 3 | 4 |
| CLIF trap instructions | 0 | 0 | 0 |
| Full register publications | 0 | 0 | 0 |
| Partial publication sites | 0 | 2 | 1 |
| Direct `fcalls` field stores | 12 | 13 | 17 |
| Interpreter initial X payload bytes | 128 | 128 | 128 |
| Process X `Vec` owner bytes | 24 | 24 | 24 |
| Native-required process X payload bytes | 8,192 | 8,192 | 8,192 |
| Scratch Y-home payload bytes | 2,048 | 2,048 | 2,048 |
| Scratch continuation payload bytes | 65,536 | 65,536 | 65,536 |
| Explicit CLIF stack slots | 0 | 0 | 0 |
| Explicit machine-frame stack slots | 0 | 0 | 0 |
| Frame-to-FP offset | 32 | 48 | 32 |

The bit-match and lattice definitions emit `Ok`, `Deopt`, and `Yield` return
sites. The counters definition additionally emits `Unwind` at its allocation
boundary. None emits an `Exception`, `Bail`, process-exit, or trap return.
That is a static exit inventory, not a claim that every runtime entry reaches
every return.

`sum32/2` emits the helper sequence `BsStartMatch`, `BsMatch`, `StoreInt`,
`StoreInt`, and `MoveXX`. Its statepoints are:

| BEAM offset | Subsite | Reason | Root contract |
| ---: | --- | --- | --- |
| 4 | instruction | garbage collection | live X prefix 2 |
| 5 | bit-match command 1 | garbage collection | live X prefix 2 |
| 7 | instruction | opaque runtime | live X prefix 3 |
| 8 | instruction | opaque runtime | live X prefix 2 |
| 9 | instruction | call | backend dataflow |

Its source-resolved checks are one emitted type guard at offset 4, emitted
bounds and shape guards at offset 5, and emitted small-integer guards at
offsets 7 and 8. Its semantic exits are three deopts, one yield, and one
return. The allocating integer command at offset 5, subsite 1 retains three
typed unresolved prerequisites: match-context type, whole-frame Y
initialization, and initialization of the live X prefix through X1. The
current helper remains semantically executable because it flushes the legacy
register homes, delegates command behavior to the interpreter's shared core,
commits extracted values only after complete success, and deopts an invalid
context. Those implementation facts do not satisfy the future statepoint
admission contract, so the diagnostic packet preserves the gaps rather than
silently resolving them.

`lattice_loop:run/2` emits four `StoreInt` helper callsites. Two distinct
backedge paths each emit one one-word X-home synchronization at BEAM offset 14.
The packet therefore reports two publication sites, not four helper
executions. Its statepoints are opaque-runtime sites at offsets 6, 7, 8, and 9
with live X prefixes 2, 3, 3, and 3, followed by a call statepoint at offset 11
whose roots require backend dataflow.
The lattice lowering reports emitted overflow guards and matching deopt exits
at offsets 7, 8, and 9, plus its yield and return exits.

`subsys_counters:add_loop/2` emits the helper sequence `MoveLiteralX`,
`HeapNeed`, `SpillFrame`, `Allocate`, `MoveXY`, `MoveXY`, `MoveLiteralX`,
`MoveLiteralX`, `CountersAddCallExt`, `StoreInt`, `MoveYX`, and `Deallocate`.
Its single unwind-materialization site is at BEAM offset 46 and names zero
constant X words, zero constant Y words, `YLen`, `StackWords`, and the unwind
buffer. Zero here is the exact empty frame at that site, not an unknown runtime
count. Its semantic statepoints are:

| BEAM offset | Subsite | Reason | Root contract |
| ---: | --- | --- | --- |
| 46 | instruction | garbage collection | live X prefix 2 |
| 52 | instruction | call | backend dataflow |
| 54 | instruction | opaque runtime | live X prefix 0 |
| 57 | instruction | call | backend dataflow |

The counters lowering reports one emitted small-integer guard and deopt at
offset 54, plus return and yield exits. The direct CLIF inventory additionally
contains the unwind return produced by the allocation boundary.

The portable current-boundary layouts in both packets are:

| Value | Size | Alignment |
| --- | ---: | ---: |
| `JitFrame` | 272 bytes | 8 bytes |
| Register-home `Term` | 8 bytes | 8 bytes |
| `JitRuntimeCtx` | 48 bytes | 8 bytes |
| `JitCodeCtx` | 80 bytes | 8 bytes |
| `NativeTarget` | 16 bytes | 8 bytes |
| `RuntimeHelperBinding` | 16 bytes | 8 bytes |
| Native entry return word | 8 bytes | 8 bytes |
| Frame status field | 4 bytes | 4 bytes |

Every interpreter process starts with a 16-element `Vec<Term>`. On the measured
x86_64 host, its known storage is a 24-byte vector owner plus 128 requested
payload bytes. Those first two X-storage rows come from the production Rust
definitions and are joined by the RA-6 tournament control. The current-native
packet reports that generated code requires 1,024 X homes. The scheduler hook
lazily widens the same process-owned vector to the 8,192-byte requested payload
extent before native entry, and the process retains it after return. This is
not a transient per-entry stack allocation. The compact 272-byte frame
therefore does not describe the whole current register-home density cost.

Each thread-local recycled `JitScratch` also requests 256 Y homes (2,048
payload bytes) and 8,192 continuation words (65,536 payload bytes). Its
free-list can retain more than one owner after nested deopt re-entry. These are
exact requested payloads, not allocator or resident-byte estimates. Headers,
rounding, spare capacity, and unwind growth remain in the explicit allocator
gap.

The real `subsys_counters:add_loop/2` runtime probe is joined to the third
static column by the exact same raw-BEAM source, entry label 4, `Entry` role,
and unique `counters:add/3` source offset 52. For its fixed 64-iteration
workload it observes one dynamic native entry attempt, one native completion,
and zero native deoptimizations or resumes. It also observes eight interpreter
callsite hits and BIF phase executions during warmup. The static packet reports
one `CountersAddCallExt` callsite at that offset. Those values remain separate:
one emitted callsite is not eight executions, and the direct native helper
path does not currently report its generic dynamic invocation count. The final
counter value proves end-to-end correctness but is not used to infer that
missing helper denominator.

The packet comes from a separate observed compile of that exact durable
definition; the scheduler-local compiler used by the runtime probe does not
accept a diagnostic batch. The join therefore proves shared source, role, and
callsite identity, not that the packet owns the particular executable address
entered by the runtime event. `JitCodeObservation` separately proves ownership
and reclamation for an observed compiler, without merging that lifetime with
the runtime denominator.

## First backend-dataflow producer evidence

The current-native packet above remains a control for the old emitter. The
first real statepoint producer now adds a separate compiler-analysis
denominator: one exact `CompilerExecutionIr` function. It does not consume
current-native frame homes, publications, CLIF, machine bytes, or runtime
events as liveness evidence. The same backend-neutral analysis is intended for
the future live JIT boundary and static AOT planning boundary, but neither
compiler path invokes it yet.

The producer computes logical live-in registers for whole-instruction
`BackendDataflow` requests. Statepoint timing is before instruction definitions
and outcome commit. The canonical sparse vocabulary contains only registers
named by verified facts or their exact trim and restore mapping closure,
ordered X then Y. A deterministic backward worklist applies every outcome's
definitions, X clobber, frame transfer, and successor. Internal subsites reject
rather than reuse instruction-wide liveness.

Committed real BEAM fixtures pin the first exact results:

| Fixture function and site | Exact roots |
| --- | --- |
| `trace_events:send_msg/2`, send commit | `X0`, `X1`, `Y0` |
| `trace_events:recv_one/0`, remove-message commit | `X0` |
| `trace_events:recv_one/0`, timeout commit | empty |
| `bif_reduction_cost:binary_to_list_catch/1`, call | `X0` |

The send result proves both explicit instruction inputs and a Y value live
through the successful commit. The two mailbox outcomes prove that
outcome-specific definitions and clobbers distinguish a nonempty live set from
an exact empty set. `wait_timeout_test:block/0` pins deterministic fixed-point
requeues around a receive cycle. `bif_reduction_cost:reds/1` covers preserve,
open, close, and chained trim transfers. The trim-focused unit packet starts
from only `Y0` and proves closure adds `Y1` and `Y2`, so sparse allocation does
not depend on incidental allocate definitions.

The analysis reports exact counters for canonical and reachable instructions,
CFG actions, statepoint sites, register facts and frame-mapping closure,
worklist pops and requeues, transfer evaluations, use and definition visits, X
clobbers, frame remaps, bitset word operations, live-in changes, emitted roots,
and empty sets. Producer-owned memory reports the observation owner, sparse vocabulary
requested and capacity bytes, live-in matrix, row indexes, predecessor counts,
predecessor owners and payload, worklist, scratch row, output owners and roots,
and partial verifier result owners and payload. Requested analysis storage is
checked against a 256 MiB per-function bound before allocation. Deterministic
analysis work is checked against 100 million units. These are load-tolerant
counters with no quiet-host, wall-time, or cgroup requirement. The borrowed
execution overlay, allocator rounding, and the independent verifier rejection
payload are excluded explicitly.

The work denominator charges modeled visits across all producer-owned scans,
including both passes of every frame-mapping closure round, preprocessing and
output construction, live-vocabulary checks for clear and set bits,
predecessor requeue scans, scratch initialization, row comparison and copying,
and partial verifier-result packaging. Binary searches reserve their maximum tree depth;
sort and dedup phases reserve `n * ceil(log2(n)) + n` units before execution.
The cap is therefore a load-independent complexity bound, not just a count of
successful fixed-point transfers. Partial-result packaging joins sites with a
single checked canonical cursor, so that phase is linear without another
allocation.

Requested peak memory is the maximum of the transient frame-mapping closure
peak and the retained analysis base plus site-root and partial-result outputs.
The base includes the observation owner, actual vocabulary capacity, live matrix, row
indexes, predecessor owners, counts and pre-dedup payload reservation,
worklist storage, and scratch row. The packet reports current retained and peak
requested bytes separately; allocator headers and rounding remain excluded.

The output remains rejection-only. A crate-private constructor populates exact
backend-dataflow evidence and leaves compiler-created term roots, storage,
materialization, locations, synchronization, reload, actions, effects, policy,
and exception evidence absent. The complete verifier must therefore reject.
Tests require `BackendDataflowUnresolved` to disappear at supported sites while
later typed blockers remain. No certificate, executable address, artifact,
binding, cache entry, publication, dispatch selection, or admission result can
leave this audit.

`FrameTransfer::Restore` now carries the analyzer-owned relation between its
source and restored logical frame sizes. The producer maps a target `Y(t)` to
source `Y(t - d)`, where `d` is the number of slots trimmed since handler
installation, and closes the sparse vocabulary only through successful
mappings. Constructed nested-handler coverage pins a two-slot restore after a
trim chain, nonzero coordinate origins, mapping boundaries, and distinct typed
rejections for a removed leading slot and an index outside the restored frame.
The real `bif_reduction_cost:binary_to_list_catch/1` restore has `d = 0`, emits
exactly `X0` at its call statepoint, and reaches the ordinary incomplete-schema
rejection. It never receives a conservative all-Y root set. The single
unresolved atomic tail-transfer function in
`otp/application_controller` similarly proves that unresolved and
proof-dependent facts fail before allocation rather than receiving a
conservative root set.

## Explicit gaps

The packet reports the following as unavailable instead of estimating them:

- post-allocation physical register assignments;
- physical spill bytes introduced by backend register allocation;
- backend stack-map bytes and root locations;
- Cranelift arena committed or reserved bytes;
- Rust and Cranelift allocator headers and spare capacity; and
- generic dynamic helper invocation counts.

The zero stack-slot rows name Cranelift's explicit IR and machine-frame
stack-slot inventories. They do not mean that post-allocation physical spill
traffic or bytes are zero. The current backend also emits no independent
interrupt-poll site; reduction accounting remains separately visible.

## Conservation and use

The fixed-function tests require:

- semantic packet statepoints to equal the VM-neutral execution overlay;
- every CLIF instruction to be source-attributed or explicitly unattributed;
- every indirect call to be a typed helper call or explicitly other;
- exact lattice publication site and word conservation;
- compiler job outcomes to conserve attempts;
- packet machine bytes to fit within exact compiler-emitted bytes; and
- live entry bindings and compiler-retained text to reach zero after owner
  drop.

Run the focused control with:

```console
cargo test -p dreamvm-jit-cranelift --lib \
  statepoint::liveness::tests
cargo test -p dreamvm-jit-cranelift --lib --no-default-features \
  --features term-heap-kernel-migration statepoint::liveness::tests
cargo test -p dreamvm-jit-cranelift --test code_observation \
  --features test-observability,unsafe-jit
cargo test -p dreamvm-jit-cranelift --test native_boundary_observability \
  --features test-observability,unsafe-jit
```

Use these counters to choose and evaluate RA-6 prototypes under ordinary host
load. Use a quiet host only when accumulated changes warrant a new timing or
hardware-counter baseline. A future implementation may reduce helper,
publication, spill, or code-size work, but it must retain the semantic
statepoint and runtime outcome contracts.
