# Native statepoints and process-owned continuation

Status: Selected by the
[runtime delivery plan](../../plans/runtime-architecture-ceiling-removal.md).
Bounded native execution exists; the complete general statepoint and
mixed-language reconstruction contract below is still an implementation target.

## Purpose

Native execution is an executor of the same process as the interpreter and
Rust homes. Its values, effects, reductions, exception, code generation, and
continuation must be exact whenever runtime control can collect, stop, yield,
reenter, migrate, or take over. The contract is shared by AOT and JIT.

This document owns logical publication and reconstruction. The
[native execution contract](native-execution-contract.md) owns VM-local text,
exact generation binding, and activation leases. The
[process contract](../process/rust-beam-process-convergence.md) owns same-pid
handoff. An interpreted child and a parked Rust parent do not require native
text, a generated frame, or the full native product to implement that handoff.

The current bounded integer product is not proof that all term families,
continuations, or mixed-language paths are admitted. Its emitted guards and
runtime joins remain qualified on their own actual surface.

## Three lifetimes

| State | Lifetime | Owner |
| --- | --- | --- |
| Moving-GC roots | One collecting operation | Exact writable activation or process slots |
| Reconstruction values | Until resume or exit reconstruction | Activation, then an exact typed outcome |
| Parked continuation | Across slots, homes, reload, and takeover | Process-owned state with required code lease |

A GC stack map does not describe every non-root value needed by an exception or
deoptimization. A machine frame cannot own a process after it unwinds. An
arbitrary Rust stack is not a root inventory.

## Descriptor and runtime join

The compiler emits an immutable, VM-neutral descriptor for each actual
boundary. It identifies:

- the exact logical definition, instruction, and proven internal subsite;
- initialized register and frame extent;
- live term roots and additional materialization values;
- source-to-destination locations, reload masks, and field synchronization;
- reductions and interrupt obligations;
- helper effect, commit phase, and allowed runtime actions; and
- exception and resume recipes.

Descriptors derive from actual CFG, initialization, liveness, and effect facts.
A zero or sentinel fingerprint is not a proof. An admitted helper and emitted
call must agree on exact roots, effects, and exits.

### Values, masks, and resume recipes

The descriptor distinguishes these logical sets; physical encoding is private:

| Set | Meaning |
| --- | --- |
| roots | Live dynamic term words in exact mutable canonical slots |
| materialize | All values needed by allowed actions, including roots and non-root reconstruction state |
| sync_in | Execution fields the runtime operation may read |
| sync_out | Fields and outputs the runtime operation may write |
| reload | Values loaded or recomputed before the continuing generated successor |

Roots are a subset of materialization. Reload draws from materialized values or
declared helper outputs. Every input has one published source, every output a
declared writer, and every action has all its reconstruction inputs. Masks
describe verified logical identities, not capacity prefixes. BEAM live-prefix
facts remain semantic inputs; an unresolved compiler-dataflow request is not a
known root set.

Locations may be running/spill slots, resident fields, binding-relative literals,
constants, or pure total recomputation from declared inputs. Recompute cannot
allocate, raise, observe mutable global state, or commit an effect. A movable
interior pointer is recomputed from a rewritten root after collection. Aliases
name one canonical mutable slot and reload from it; duplicate mutable root
locations are rejected.

The initial complete contract includes every live dynamic ExecutionWord in the
root contribution, even when its runtime tag names external storage. A static
constant or binding-owned literal may be reconstructed without a dynamic slot.
Other exclusions need actual provenance and lifetime evidence. An escaped value
transfers its exact Fragment, manifest, or binding lease before its source can
retire.

A resume recipe identifies an exact instruction and internal subsite, including
retry before mutation, the normal or exceptional successor, continuation after
commit, and return. Deopt does not restart a function from its entry arguments.
Frame and exception recipes reconstruct X, Y, float values, continuation frames,
handlers, and rooted class/reason/stack at that same point. A missing generated
resume entry falls back to the interpreter at the exact logical point.

### Admission and emitted-call checks

Canonical compiler facts must cover reachable control flow, initialization,
uses/definitions, liveness, normal/guard/exception/call/tail/suspend/effect edges,
and analyzer-owned internal subsites. The backend cannot fill missing facts by
guessing from an opcode. Unknown or unsupported facts select the interpreter.

Admission validates descriptor relationships and exact helper effects. The
emission audit checks that publication dominates collecting or escaping calls,
continuing reload follows them, and every side exit uses a declared action.
Source mapping distinguishes BEAM work from compiler scaffolding. Backend
failure or missing required audit metadata prevents publication. Independent
execution controls still qualify behavior; this is not a formal machine-code
proof or permission to add a second admission path.

Static root-schema identity belongs in admission. Each collecting call creates
a fresh dynamic root scope under current process/activation/storage authority;
no certificate retains a mutable slot pointer or a collection epoch. Entry and
resume validate the exact product, target, term/helper/statepoint/root schemas,
code generation, observability, and execution owner. Stable qualification can
be reused within an uninterrupted invocation.

### Exact binding lifetime

At runtime the descriptor joins one exact CodeBindingLease, the original
process activation, and exclusive execution authority. Artifact identity is
not VM identity or permission to execute a code generation. A running
activation borrows its binding at ordinary helpers and local calls. A parked
continuation retains an owned lease and reacquires a fresh execution lease
when resumed. No atomic clone is required merely because another leaf runs.

## Running and stopped storage

Logical register identity is independent of bank and spill encoding. Running
state is scoped to the scheduler activation or equivalent exact execution
owner. A descriptor selects initialized live slots; capacity is not root
extent. Never publish a maximum bank just to make the collector convenient.

Parked state is compact, process-owned, and independent of the last scheduler,
thread-local scratch, or raw native return address. It retains every root,
non-root reconstruction value, frame, effect phase, reduction ledger, and
binding needed by its next legal action. Pure Rust processes allocate BEAM
state lazily.

Exact storage is the initial control. Pooling, sparse encoding, machine-stack
conventions, and backend stack maps require a measured consumer, not another
universal frame or parallel continuation representation.

## Operations and required publication

| Operation | Required state |
| --- | --- |
| Proven inline computation or bounded read | Valid lexical sources; exact cold failure reconstruction |
| Fitting construction or bounded synchronous effect | Reserved destination, original roots and owner, once-only effect phase |
| Collecting helper | Exact writable roots, required materialization, and reload |
| Yield, suspension, deopt, exception, or takeover | Complete process-owned logical exit state |
| General reentry | Owned parent continuation, child arguments, roots, exception edge, and one terminal |

These are compiler/runtime facts, not labels inferred from a BIF name,
stateless registration, or successful normal return. A leaf may panic; its
boundary contains Rust unwind and reconstructs the cold outcome. A bounded
effect still cannot be replayed.

The [operation-cost design](../runtime-operation-costs.md) seeks inexpensive
ordinary work. It permits reuse of stable context inside a valid scope and
removal of redundant ABI construction, snapshots, or publication when actual
facts justify it. It does not omit state required by a collecting or escaping
outcome. Native code must not resume while Rust holds a conflicting mutable
view, or retain a borrowed source through mutation and handoff.

## Publication and resume

Before a boundary, finish fallible reservation and write descriptor-selected
state into exact owned or borrowed writable slots. Join those slots to the
canonical RootInventory. Only then may collection or an escaping action run.

After reservation, publication into already-owned slots is non-allocating and
infallible while execution is exclusive. A committed effect has reserved
space for its required exit state. The generated helper ABI is a memory boundary:
it cannot declare published slots inaccessible or read-only, let stores move
past collection, or reuse a pre-collection SSA word after its slot is rewritten.

Runtime helpers receive a scoped borrowed execution view, not another process
owner. That view cannot enter a future, trap, resource, or exit record or cross
threads. Helper-private terms are rooted during the call; results and exceptions
move into declared rooted outputs before the scope ends. Continue uses those
outputs directly. An escaping result owns its spill and exact code lease, never
a bank pointer or thread-local scratch reference.

After collection, reload every moved root required by the continuation. After
a cold exit, generated execution has ended before another executor consumes
the state. Resume validates process, activation, attachment, storage, binding,
interrupt, and trace epochs at the point they can have changed. Stable
qualification within an uninterrupted invocation is reused; dynamic lifecycle
and code observations are not cached indefinitely.

A fitting Continue result needs no general cold-exit allocation. Other actions
have one typed outcome and consuming terminal: Return, Yield, Suspend, Raise,
Deopt, Stop, Takeover, or Reenter. Exact names and ABI discriminants belong to
the selected product. Adding an action must update compiler facts, emission,
verification, reconstruction, and its runtime consumer together.

A refusal before mutation preserves the source. A pending operation retains
its actual cursor and paid phase. Recreating it or replaying a completed effect
is forbidden.

## Reductions, interrupts, and effects

Charge the source instruction and semantic work once at their prescribed
phase. Conversion, helper, trace, and continuation work have their actual
owner. Native execution cannot create a favorable benchmark by omitting
charges, failing to yield, or changing the original workload's polls.

Every admitted loop has a verified bound between interrupt observations.
Close, tracing, code change, debugger takeover, and supported scheduler changes
must make progress. Poll placement and caching can change with evidence while
the logical obligations remain.

Effects have one preparation and commit boundary. The continuation says
whether the effect is not begun, prepared, committed, or settled. Exceptions,
deoptimization, cancellation, and parent resume cannot perform it twice.
Source and destination refusal preserve the correct owner and pending action.

## Exceptions, panic, and nested reentry

Exception class, reason, stack, catch state, and source position reconstruct
through the same process contract as the interpreter. A contained Rust panic
cannot unwind through generated code or leave a half-published child.

General reentry publishes and parks the parent, unwinds the native frame, and
runs the child through ordinary dispatch. Child GC, yield, receive, exception,
trace takeover, or reload does not depend on a retained machine stack. The
parent resumes only after one legal terminal under fresh execution authority.
Nested Rust/BEAM calls use this same continuation schema, not another native
parent stack.

The interpreter remains a deliberate tier for uncertified definitions and
reconstruction. A local native miss does not justify replaying a whole region
with committed work or preserving the removed owning-term ABI as a fallback.

## Code lifetime and AOT/JIT

Code-server generation lifetime, immutable text ownership, binding admission,
and activation/continuation leases remain separate. Current and old generations
may share text without sharing their invocation semantics. External calls
observe current code; retained local execution preserves its admitted exact
binding. Purge, stale compilation, shutdown, and identical-byte reload are
part of the consumer proof.

AOT and JIT share logical execution IR, effects, descriptors, helper catalog,
and reconstruction. Producer-specific loading and machine bytes remain
separate. Historical linked text does not become executable through a raw
address wrapper.

## Validation and physical alternatives

Use the same mixed-language and pure-BEAM consumer as the delivery plan. At
integration, force collection at actual boundaries, make each live slot a sole
root, poison unlisted slots, and compare reconstructed state with the
independent interpreter and pinned OTP. Exercise nested and tail calls,
exceptions, cancellation, tracing, reload, and suspended lifetime. Add only
missing focused cases while prototyping; broader safety and release checks
qualify the integrated product.

Measure useful native work, boundary frequency, published and reloaded words,
helper and snapshot traffic, compilation, code/metadata bytes, retained spill,
scaling, and latency tails. Native entry counts are not a performance result.

A mechanism check also demonstrates actual useful native work and its control
flow, not just artifact binding or wrapper entry. Reuse the fixture's real
scheduler/module/registry context; a harness that bypasses admission can miss
source-shape and context failures. Preserve the first refusal or side exit in
diagnostics rather than letting a later Return hide it.

The first broad operation remains a real gen_server request/reply with a Rust
helper, then non-tail and tail calls and nested same-process reentry. It covers
mailbox wait, allocation, forced collection, exceptions, yield/suspension, and
trace takeover. Movement joins this proof when supported, without forcing an
unimplemented transfer prerequisite onto the fixed-residency prototype.

Explicit descriptor-selected publication is the initial mechanism. Backend
stack maps are a conditional physical alternative for transient collecting
calls whose frame stays active. They cannot own a suspended or reentering
parent. Register layout, spill encoding, call convention, and poll policy stay
open to measured improvement under the same logical contract.
