# Runtime architecture ceiling removal

## Purpose

This plan owns the structural prototype and migration program opened by the
OTP performance gap work. The existing
[performance plan](otp-performance-gap-closure.md) remains the authority for
workload priority, attribution, complete-row acceptance, and baseline updates.
This plan owns the runtime contracts, competing layouts, dependency order, and
deletion of mechanisms whose architecture imposes a measured ceiling.

DREAM and erly are pre-1.0. No private layout, internal ABI, crate boundary, or
unreleased Rust signature prevents selecting a cleaner and faster design.
Exact pinned-OTP behavior, natural Rust interop, multiple-VM isolation, and
lightweight-process density remain mandatory.

## Current judgment

The following current mechanisms are not accepted endpoints:

- owning execution terms whose register movement clones and drops graphs;
- separate fixed-size Rust allocations for ordinary boxed terms;
- a collector that moves cons storage but hash-traces stable ordinary boxes;
- graph-shaped detached ownership and repeated cross-home materialization;
- split lifecycle, task, queue, membership, route, and producer lookup;
- thief-selected migration before an owner makes a locality decision;
- permanent process X-bank widening for native entry;
- whole-region native rejection and whole-function replay;
- one indirect physical helper convention for every operation; and
- compilation and executable text owned once per scheduler.

The broad replacement direction is selected. Private execution words become
copyable and non-owning. Process heaps and self-contained fragments own term
graphs. One scheduler holds an exclusive process run lease. Native execution
uses exact statepoints and single-commit side exits. Generic compiler facts and
immutable text may be shared while VM semantic state remains local.

Concrete layouts are not selected. Pointer versus offset terms, moving versus
nonmoving collection, public root backing, fragment placement, process
residency, register storage, baseline execution engine, native calls, maps, and
code sharing proceed through measured tournaments.

## Required authority split

Implementation designs keep these concepts distinct:

- `VmTermContext` is a stable VM-local handle whose atom, identity, literal,
  and semantic tables evolve through their defined lifecycle;
- `TermStorage` or `RegionSet` keeps process heaps, fragments, literals, and
  external payloads alive;
- a public root scope keeps borrowed Rust terms call-scoped and GC-safe through
  the selected physical mechanism;
- `ArrivalCell` is a migration-stable cross-thread admission endpoint;
- `RunLease` grants one scheduler exclusive mutable process access;
- `TextArtifact` owns immutable native text and offset metadata; and
- `CodeBinding` owns one VM module generation's literals, imports, helpers,
  dispatch, epochs, and text lease.

These authorities often travel together but are not interchangeable. Crates
consume one term reachability, fragment, PID ingress, wake, migration,
statepoint, and code-lifetime protocol rather than inventing local variants.

Semantic identity equality, ordering, and hashing remain separate from routing
authority. VM-domain tokens authorize local routing but do not enter semantic
hashing while an internal identity and its external canonical form can compare
equal.

## Lightweight-process memory bar

Process density is a core runtime requirement. A throughput candidate does not
succeed if it makes idle or lightly active BEAM processes materially heavier.

Every representation, process, scheduler, mailbox, register, or native-cache
packet separates live payload from:

- resident, arrival, directory, queue, timer, monitor, and alias metadata;
- heap and stack minimum, capacity, reserve, peak, and post-peak shrink;
- suspended register storage and schedule-boundary copy words;
- mailbox metadata and payload slope;
- fragment live bytes, dead slack, integration age, and retained backing;
- moving collector reserve or nonmoving fragmentation;
- allocator active, retained, and resident memory;
- native text, statepoint, deopt, and source-map bytes; and
- scheduler, VM, host runtime, and thread-stack fixed cost.

Compare DREAM with pinned OTP at 10K, 100K, and increasing counts up to the safe
host limit for idle, sleeping, runnable, mailbox-bearing, linked, monitored,
and spawn-churn processes. Use proportional set size when artifacts are shared.

## Change classes

A performance candidate claims removal of measured physical work. It must move
the predicted counter and improve a representative integrated consumer.

An architecture enabler may be performance-neutral when it establishes a
demonstrably better invariant, safety property, API, deletion seam, or required
input to an accepted higher-ceiling design. It must have a named consumer or
migration step, avoid material performance and memory regression, and give
every temporary bridge a deletion condition. It lands as design or enablement
work, not under a false performance claim.

A semantic repair restores exact behavior. It does not need a performance
claim and cannot weaken the performance controls silently.

## Work packages

### RA-0: contracts, counters, and memory attribution

- [x] Record term-space, public-root, fragment, ingress, wake, run-lease,
  statepoint, and code-lifetime state machines, alternatives, and decision
  gates in the
  [runtime authority protocols](../design/runtime-authority-protocols.md)
  without selecting tournament layouts.
- [ ] Add structural counters for term storage, fragments, resident lookups,
  route epochs, wake sequences, register publication, dynamic native work,
  statepoints, compilation, and code sharing.
  - [x] Count term outer storage, cons backing, clone and release actions,
    copy requests and representation modes, graph visits, and detach roots at the
    physical ownership boundaries in every supported term feature shape.
  - [ ] Take the term caller-thread snapshots at stopped scheduler boundaries
    and add them to the assembled runtime packet.
  - [ ] Add fragment, resident lookup, route epoch, wake sequence, register
    publication, native, statepoint, compilation, and code-sharing families.
- [ ] Add the decomposed 10K, 100K, and safe-capacity process-memory harness
  with a pinned-OTP control.
  The maintained idle aggregate packet now supplies same-PID baselines,
  adjacent DREAM/OTP blocks, exact topology and process conservation, bounded
  ancestor-aware admission, pressure validity, and a pinned-OTP control.
  VM-owned decomposition and a retained safe-capacity campaign remain open.
- [ ] Add data-only BEAM CFG, use, def, effect, liveness-input, and source facts
  in a DREAM-local interface.
- [ ] Add a preliminary DREAM compiler execution IR plus action and statepoint
  vocabulary without freezing storage or root mappings.

Exit: every prototype has a load-tolerant work packet, process-density packet,
correctness matrix, and named state-machine authority.

### RA-1: term, collector, and public-borrow tournament

- [ ] Prototype tagged pointer, storage-relative offset, and credible hybrid
  execution words for common objects, one literal arena, and one attached
  fragment.
- [ ] Compare a generational moving heap with a nonmoving page or Immix-like
  traced heap and retain a safe backend in every packet.
- [ ] Compare GC-rewritable root slots, Rust-enforced borrow and freeze,
  call-fragment allocation, and nonmoving structural borrowing.
- [ ] Prove cross-context equality, ordering, hashing, formatting, identity,
  and routing authority without a universal hot-path object table.

The maintained shadow evidence now includes repeated minor collection through
promotion ages one to three, sparse through dense remembered edges, actual
post-sweep allocation across clustered through scattered multi-page holes,
nested multi-root call-fragment integration through the RA-2 authority, and
compile-fail call-scoped borrow and freeze controls. These close bounded
selection dependencies without selecting a production collector. Real
allocator and locality cost, major collection, pause tails, process density,
production fragment integration, and generated-code roots remain open. The
last item belongs to RA-6 and is not duplicated in the RA-1 shadow kernel.

Exit: word addressing, collector, public borrow, and access-context leaders are
selected for integrated work. Final collector selection waits for fragment,
process-heap, native-statepoint, density, and tail evidence.

### RA-2: fragment ownership and Rust interop

- [ ] Define mutable-builder, unique, shared, attached, integrated, and retired
  fragment states with exactly-once external manifest release.
- [ ] Compare exact-size, chunked, offset, and seal-time-swizzled construction.
- [ ] Copy a sender-retained BEAM graph once into a transferable fragment and
  permit direct construction only for consuming builders or fresh unpublished
  construction with proven non-aliasing and no sender observation.
- [ ] Compare direct receiver allocation, inline tiny messages, attached
  fragments, segment adoption, and copy or integration during collection.
- [ ] Preserve escaped received subterms and bound root-offset retention of a
  much larger otherwise-dead fragment.

Exit: migrated shapes no longer use per-node atomic detached ownership or the
extra staged graph build. Rust borrowing and ownership remain natural.

### RA-3: routing, wake, and balancing on current records

- [x] Select a generation-stamped owner-grant protocol in a counter-first
  shadow tournament and join `Accepted -> InFlight` to a borrowing run lease,
  source-local extraction guard consumed by atomic transfer, move-only boxed
  resident, and bounded Loom proof.
- [ ] Replace thief-popped victim tokens with owner-granted transfer under
  current process storage.
- [ ] Publish coalesced idle demand outside the ordinary process signal stream.
- [ ] Define producer, drain, notification, and owner sequences with a
  drain-before-park recheck.
- [ ] Model stage, drain, park, migration, close, exit, stale route, and PID
  reuse in Loom.
- [ ] Compare pull, push, fresh-child, recent-IPC pinning, same-NUMA, and
  no-migration policies.

The packed demand cell now sits behind production-safe, move-only authority in
`dreamvm-resources`. One preallocated recovery slot per destination retains an
in-flight physical owner across unwind, close, token re-drop, and mutex poison
recovery. `Accepted` holds no physical owner: one source call wins
`Accepted -> InFlight` before exposing its token or returns its unchanged
candidate. Separate topology-aligned home and lifecycle handles make the real
close races representable without numeric selectors. Unit and Loom coverage
pin exact table and role rejection, simultaneous destinations, close versus
transfer and completion, deposit versus drain, source-to-terminal recovery,
terminal generation exhaustion, and a successful path with no recovery-slot
access. This is the bounded authority and recovery substrate only. It does not
wire sealed resident storage, scheduler selection, migration queues,
notifications, or thief-path deletion, so the production adoption items remain
open.

Exit: nonparallel Phoenix fixed work is no worse than stealing disabled,
parallelizable work improves when capacity exists, compute fanout retains
useful balancing, and no wake, message, ordering, or priority is lost. Final
ingress storage remains coupled to the resident tournament.

### RA-4: PID directory and resident layout

- [x] Compare a lazily segmented stable ingress plus scheduler-local hot
  resident, a VM-stable cell under an exclusive lease, and split indexed hot
  fields plus stable large owners. Select the lazily segmented ingress and one
  scheduler-local boxed resident.
- [x] Join the selected layout to the owner grant and prove exactly one resident
  owner across local execution, migration, recovery, endpoint loss, process
  close, and VM teardown.
- [ ] Define vacant, active, moving, closing, and dead PID entry states with
  generation, route epoch, reuse, and reclamation policy.
- [ ] Keep same-owner send on scheduler-local residency rather than a shared
  wake cache line.
- [ ] Keep the candidates shadow-only until process-heap shape, register
  publication, and native quiescence are proven.

Exit: one validated lookup reaches hot state in the leading shadow candidate,
migration does not copy a large record per turn, post-migration locality is
bounded, and idle process metadata meets the density bar. Production keying is
not deleted yet.

### RA-5: common process heap migration

- [ ] Move lists, tuples, floats, bignums, plain identities, and descriptors
  into the selected word storage one family at a time.
- [ ] Add verifier and forced-GC coverage before deleting each legacy box path.
- [ ] Add owner-relative local identities only after cross-VM, distribution
  lifecycle, equality, hash, order, ETF, and routing proofs.
- [ ] Keep large binary bytes and native resources externally owned with exact
  manifest accounting.
- [ ] Give every migrated family exact provenance and root support in the
  current native path, or disable native execution for that family until RA-6.

Exit: common register moves are plain word copies, common allocation is a
checked bump, and ordinary live objects no longer need per-box reference counts
or GC ledger entries.

### RA-6: running state, statepoints, and execution engines

- [x] Compare scheduler-local full registers plus compact spill, a small
  process-inline bank plus pooled overflow, and a hybrid dirty register cache.
  The [shadow tournament](../perf/experiments/register-storage-tournament.md)
  retains the full scheduler bank as the provisional capability leader, not a
  production selection. The next proof compares scheduler-local pooling and
  remote return against a synchronized shared pool, then adds exact backend
  roots and dynamic fixed-work counters.
- [ ] Define `StatepointDescriptor`, `ExecutionState`, and `NativeExitRecord`
  with provenance, materialization, synchronization, effect phase, source,
  generation, reductions, action, and exception reconstruction.
- [ ] Publish only fields named by each statepoint synchronization mask rather
  than materializing a full process frame at ordinary helper calls.
- [ ] Compare explicit spills, Cranelift stack maps, fixed home slots, and the
  selected collector's trace requirements.
- [ ] Compare one atomic interrupt reason word with scheduler-local cached state
  plus remote publication flags, including ordering and takeover latency.
- [ ] Compare a full Cranelift baseline CFG, a threaded or superinstruction
  word interpreter plus optimizing JIT, and a template baseline plus JIT.
- [ ] Keep the interpreter an independent semantic oracle. Share validated
  facts and effect vocabulary broadly, and share compiler execution IR only
  between AOT and JIT.
- [ ] Compare bounded machine-stack calls, flat BEAM continuation dispatch, and
  a hybrid call convention.
- [ ] Catch Rust panics before every generated `extern "C"` boundary, forbid
  unwinding through generated frames, and prove same-process re-entry cannot
  create concurrent scheduler-register activation.
- [ ] Run one direct `gen_server` call vertical through send, receive, wait,
  allocation, forced GC, exception, yield, exact slow operation, migration,
  tracing takeover, and Rust interop.

Exit: dynamic direct work, not compiled entry count, materially improves. No
committed effect replays and process memory, fairness, and interop remain exact.

### RA-7: resident integration, broad execution, and code sharing

- [ ] Integrate the selected ingress, directory, resident, queue, and wake
  layout, then delete duplicate keying after RA-6 proves quiescence.
- [ ] Expand direct execution from source-attributed slow-operation and
  transition budgets while leaving cold, slow-dense code in the cheaper tier.
- [ ] Separate the durable publication ABI, private generated ABI, and exact
  effect-classed helper ABIs.
- [ ] Start with a bounded non-evicting host text arena and a VM-generation
  active binding lease that local calls inherit without per-call reference
  counting. Byte and entry caps use compile bypass or admission failure.
- [ ] Compare shared analysis with VM-local text, shared baseline plus
  VM-specialized optimized text, fully shared text, and linked AOT baseline
  plus host JIT.
- [ ] Prove reload, old code, purge, tracing, late compile, shutdown, and two-VM
  collision isolation before adding cache eviction.
- [ ] Keep old-generation local calls old, resolve external and dynamic calls
  through a VM-local current-export descriptor, and give cross-artifact direct
  calls common lifetime ownership or a stable trampoline.

Exit: useful framework execution is broadly direct, one source does not compile
once per scheduler, and one-VM hot work does not pay a fleet-sharing tax.

### RA-8: maps, mailbox, compact registries, and fleet mode

- [ ] Compare heap flat maps, owner-local heap HAMT, fragment-owned immutable
  nodes, external non-owning maps, and transient builders on real distributions.
- [ ] Keep the contiguous common mailbox and compare contiguous chunks or an
  upgrade-on-demand stable form for long selective mailboxes.
- [ ] Move monitor, alias, timer, and reference registries to compact local keys
  only after identity compression and counters establish value.
- [ ] Compare dedicated, lazy, parked, host-budgeted, and scheduler-context
  lease policies for many mostly idle VMs without taxing one or two VMs.

Exit: no general Rust container or fleet policy remains on a critical path
without a retained workload and memory packet.

### RA-9: delete bridges and establish the new baseline

- [ ] Delete owning execution words, ordinary per-box ownership, graph-shaped
  detached terms, stable-box GC ledgers, duplicate process keying, thief-popped
  migration, permanent full process X widening, whole-function replay, frame
  status proliferation, uniform helper calls, and duplicate text caches.
- [ ] Update ADRs, crate scopes, Rust guides, generated-code inspection,
  performance status, and the active performance frontier.
- [ ] Run full preflight at the major integration and push checkpoint.
- [ ] Run the quiet-host baseline after retained changes make the stop in
  parallel work worthwhile.

Exit: transitional hot paths are gone and the new baseline determines the next
performance frontier.

## Parallel execution

After shared schemas land, the agent pool can run these non-overlapping lanes:

| Lane | Early work | Exclusive production ownership |
| --- | --- | --- |
| Term and GC | Shadow representations, collector and memory packets | Term encoding and heap kernel |
| Fragments and interop | State machine, public roots, fixtures and manifests | Fragment and NIF backing after interface selection |
| Process and scheduler | Counters, Loom, owner grants and resident prototypes | Directory, resident store, queues and migration |
| Native execution | Generic facts, semantic IR, statepoints and diagnostics | New emitter after term and state schemas freeze |

The primary maintainer owns state-machine schemas, OTP adjudication,
cross-crate ADRs, integration order, retain-or-revert decisions, and deletion.
Only one lane edits a representation kernel, process store, migration core, or
compiler emission core at a time.

Erly extraction follows a proven DREAM data surface and another real consumer.
It does not block the first runtime vertical. Runtime layout and VM policy stay
in DREAM.

## Stop and revision conditions

Stop or revise a candidate when it:

- adds a universal lookup or reference count to common term, process, or call
  paths;
- moves measured work into statepoints, spills, helpers, fragments,
  compilation, context delivery, or retained memory;
- materially reduces lightweight-process density;
- cannot preserve natural safe Rust borrowing;
- creates a permanent dual representation or general compatibility layer;
- taxes the common one-VM case solely for a many-VM stress case;
- depends on an unmodeled GC, ingress, wake, migration, or purge race; or
- loses its named downstream consumer.

Revise rather than automatically reject a neutral candidate that establishes a
simpler, safer, or necessary architecture seam. Record that value directly and
do not fabricate a performance result.
