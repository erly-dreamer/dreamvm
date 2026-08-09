# Runtime architecture ceiling removal

## Purpose

This plan owns the active structural-convergence program opened by the
[OTP performance gap plan](otp-performance-gap-closure.md). The performance
plan remains authoritative for workload priority, attribution, complete-row
acceptance, and baseline updates. This plan owns the runtime contracts,
dependency order, production migrations, evidence, and deletion gates needed
to remove architectural ceilings before more local optimization continues.

DREAM and erly are pre-1.0. No private layout, internal ABI, crate boundary, or
unreleased Rust signature prevents selecting the better design. Exact
pinned-OTP behavior, natural Rust interop, multiple-VM isolation, and
lightweight-process density remain mandatory.

This plan ends at one exact checkpoint: **core structural convergence**. It
does not require every term family, execution engine, placement policy, or
fleet optimization to be final. Work that is safe only after that checkpoint
lives in the
[runtime architecture continuation plan](runtime-architecture-continuation.md).
The continuation plan cannot be used to defer an authority split, bridge, or
proof required by the checkpoint below.

Detailed state machines remain in the
[runtime authority protocols](../design/runtime-authority-protocols.md), the
[term and heap migration](../design/term/term-heap-kernel-migration.md), the
[scheduler migration design](../design/scheduler/scheduler-migration.md), and the
[native statepoint kernel](../design/native/native-statepoint-kernel.md). The
[Rust and BEAM process-convergence plan](rust-beam-process-convergence.md)
specializes C1 through C5 into the selected same-pid interop vertical. This
plan names joins and gates rather than restating those protocols.

## Selected architecture and production status

The selected architecture is no longer a list of unconstrained tournaments.
The ledger distinguishes a decided target from current production state so a
shadow proof is never mistaken for a live consumer.

| Boundary | Selected architecture | Current production status | Core closure |
| --- | --- | --- | --- |
| Execution term | One private 64-bit `ExecutionWord` that is `Copy`, has no drop glue, and never owns a graph. Running and stopped VM storage moves only this word. Public Rust uses natural `OwnedTerm` values and call-scoped borrowed handles. | The private proof word and header freeze the encoding, but production `Term` still has owning clone and drop behavior. | Make the private word authoritative in every X, Y, stack, root, heap, fragment, message, scheduler-bank, activation-spill, exit, and stopped-continuation slot. |
| Term ownership | One `RegionSetOwner` inside each `ProcessHeap`, plus literal owners, fragments, and exact external manifests, owns storage. The owner has fixed direct spaces and lazy paged cold attachments and descriptors. A deferred family may use a family-specific owner-level descriptor, but its owner never enters execution-word storage. | The root inventory, one-way family bridge, C1 contract and layout packet, private term-only Slice 4 owner, append-only attachment, projection, immediate scan, and both Slice 5a root-adapter packets are real precursors. The expanded owner-placement tournament rejects every safe composition. The joined storage-kernel tournament retains the current full exact-domain marker and higher-ranked owner scope, B4 as a separate unified-backing control, and B5 as a coallocated leading hypothesis. It proves checked semantic limits and layouts, dense and packed exact-start equivalence, and semantic stopped-relocation conservation. Its reports distinguish proved facts from projected and unproven raw-kernel properties. It proves no raw allocation, provenance, deallocation, or production constructor. The resident-mailbox tournament selects a direct 16-byte closed value and a common entry bounded at 32 bytes with zero indirections or placement allocations. All results remain inactive evidence: the core is not embedded in `ProcessHeap`, production mailboxes are unchanged, and `AttachedUnique` minting remains private proof machinery. | No current ADR authorizes a RegionSet allocation kernel. Coordinate the next ADR 0041 amendment to explicitly extend ADR 0009's narrow ADR 0013 canonical-kernel exception and reconcile canonical words with separate storage ownership. Only afterward implement B4 and B5 against one mandatory Miri, property, fault, allocator, density, relocation, projection, and workload matrix, then select only a candidate that closes it. ADR 0009 governs later algorithms over an accepted shared representation, not a structurally different safe fallback. Then implement the selected mailbox schema as part of the atomic 5b holder conversion, complete the 5c trace, quiescence, retirement, reuse, and density joins, and continue the list and tuple vertical while isolating every remaining family behind an owner descriptor. |
| Heap and roots | One compacting generational process heap contract, one typed `RootInventory`, a safe algorithmic backend, and a measured feature-gated arena backend share identical words, roots, manifests, and behavior. | `RootInventory` is production authority. Collector, density, and safe-backend packets remain partial inputs to production migration. | Replace the old cons slab and stable-box ledger for migrated families, prove minor, major, and full movement, and pass the default density gate. |
| Detached ownership | One canonical exact `Fragment` authority owns a self-contained graph, root offsets, attachments, and its exact external manifest. Its lifecycle covers mutable building, unique and explicitly shared sealed owners, attachment, integration, and retirement. Attachment retention is the core default. Public owned Rust terms are explicit boundary values, not the VM mailbox representation. | `OffHeapTerm` remains the generic detached owner across runtime subsystems. Fragment evidence is shadow-only. | Replace every generic detached `OffHeapTerm` boundary, prove the complete lifecycle and exactly-once manifest release, and defer chunking, segment layout and adoption, inline placement, and integration policy to measured continuation work. |
| Process authority | ADR 0043 selects one joined generation-stamped admission transaction, stable `ArrivalCell`, scheduler-local boxed resident across every execution kind, non-cloneable `RunLease`, per-sender-target ordering, and consuming owner-granted transfer. | C3-D1 and C3-D2 process-layer precursors are present: one VM-shared `PidDirectory` joins nonwrapping fresh-PID allocation, `+P`, a private generation-stamped cell, liveness, the optional route, a nonwrapping route epoch, coherent exact route resolution, and exact destination activation or source restoration. Production staged delivery now consumes one exact route and the receiver reclassifies its typed wake. The scheduler does not publish `Moving`; movement still uses the compatibility adapter and `MigrationOverride`. Resident flight, final wake ownership, close, reuse, and transfer remain split. | Join the full PID-directory lifecycle, every remaining ingress and control frontier, wake and park protocol, all eligible transfer directions, pinned attachment handling, and native quiescence to one resident owner. |
| Rust and BEAM process execution | ADR 0045 selects process-owned MFA and fun apply as an active-mode transition of one pid, resident, mailbox, lifecycle, and process-local state owner. Process call and explicit isolated eval remain distinct. | Native MFA and fun apply still create transient helper processes. Async and thread homes still remove mailbox terms through `TaskBridge`. The selected endpoint has no production adoption. | Publish and resume one native parent around interpreted or generated child execution, preserve exact roots, scheduling, cancellation, and code lifetime, adopt every process home, then delete helper and second-mailbox bridges. |
| Native statepoints | A scheduler-local running bank and compact process-owned spill use descriptor-verified explicit publication. Typed exits, effect phases, exact roots, reductions, exceptions, interrupts, and continuations reconstruct one process without replay. AOT and JIT consume one schema. | A shared static schema and verifier precursor exist. No production generated path consumes a runtime admission certificate. | Complete one real `gen_server` vertical, including nested and tail calls, same-process re-entry, parent continuation ownership, moving GC, migration, takeover, and Rust interop. |
| Native code lifetime | A safe loader consumes one closed `ObjectModule` product and moves separate sealed text and material maps by value into a VM-neutral closed `TextArtifact` with exact ledger and typed platform-unwind disposition. One bounded non-evicting store is VM-local and shared by that VM's schedulers. Exact closed-product equality precedes provider-prefix checks, and one-shot `BindingOpen` joins text to one fully committed generation. | ADRs 0042 and 0044 close the product, ownership, and binding contract. Key-v2/manifest-v1 admission and static catalog selection are active. P1 supplies the private inactive safe loader, by-value mapping draft, and real reclaim proof. P2 supplies isolated saturating physical-owner accounting plus the VM-neutral closed artifact and exact ledger without changing content identity. Store-free P3 prerequisites prepare one exact one-shot artifact build, retain exact runtime identity as inert VM composition state, capture a representative product corpus, and select fixed declarations with checked aggregate reservation arithmetic. The P3 VM-local store, P4 generation seal, and binding open are absent. `LegacyPerHookBindingV1` remains. | Implement P3 one VM-local store, then P4 generation publication. Cover every route before deleting per-scheduler compiler text, raw handles, address lookup, and retirement backstops. |
| Evidence | Structural counters are the loaded-host feedback loop. Real fixtures, the independent interpreter, pinned OTP, Loom, fault injection, density packets, and unsafe evidence close correctness and representation gates. | Several precursor packets exist, but no integrated production packet spans the selected term, resident, statepoint, and binding authorities. | Pass the exact checkpoint gate in this plan, then run one full preflight and the quiet-host baseline. |

The execution-word decision tightens the transitional contract described by
the term migration design. An unmigrated family may retain an old payload only
inside a `RegionSetOwner` or fragment-manifest descriptor. A copyable execution
word refers to that descriptor. The old owning value itself cannot be stored in X,
Y, a stack, a root, a message, a spill, or a stopped continuation. Wave 1 must
amend the term design and governing ADRs before a constructor crosses.

## Non-negotiable core invariants

- Copying or dropping an `ExecutionWord` performs no retain, release, trace,
  allocation, or family dispatch.
- One typed root schema names every running, stopped, detached, literal, and
  native term-word location that can survive a moving collection.
- One `RegionSetOwner` inside `ProcessHeap` atomically replaces legacy heap
  owners. It is never an additive sidecar or scheduler, PID, or rare-state
  table. Ordinary direct projection performs zero attachment or VM-domain work.
- A process graph is owned by one process heap or one canonical `Fragment`
  authority with exact root offsets, attachments, and manifest. A public
  `OwnedTerm` is converted deliberately at the Rust boundary and never becomes
  a generic VM detachment mechanism.
- One PID entry owns lifecycle and ingress. One resident owns mutable process
  state. One `RunLease` authorizes execution. Route identity never substitutes
  for any of those authorities.
- Work becomes runnable only after every causally prior ingress, wake, timer,
  port, native-completion, distribution, source-control, and migration
  frontier is reconciled to the exact resident generation.
- A native activation holds the exact `CodeBinding` and term-storage leases
  needed by its statepoint, parent continuation, exit, suspension, or resume.
  A raw address or counter snapshot is never a lifetime authority.
- The interpreter remains an independent semantic oracle. AOT and JIT may
  share compiler execution IR and statepoint schemas, but generated metadata
  cannot certify itself.
- One-VM work pays no fleet-wide lookup, lock, reference count, or text-cache
  coordination tax. Process density cannot be traded away for local
  throughput.

## Core structural-convergence checklist

The order below is a dependency order, not a request to serialize independent
prerequisites. A later item may be prepared early, but it cannot claim
production authority before the authorities it consumes are real.

### C0: close contracts and inventories

- [x] Amend the term migration design and ADRs so the authoritative private
  execution word is `Copy` immediately, while legacy families live only in
  owner-level descriptors. Preserve the public `OwnedTerm` and borrowed-handle
  API boundary. ADR 0041 owns this closure.
- [x] Freeze the selected schema ownership and compatibility boundaries. ADR
  0041 owns term-word, object-header, root-inventory, and Fragment authority;
  ADR 0042 owns the exact native execution product, key-v2/manifest-v1 split,
  complete-generation seal, and late binding-open contract. The current
  statepoint schema remains rejection-only, and no placeholder fingerprint or
  ABI-major-2 product is selected.
- [x] Select the same-pid Rust-to-BEAM consumer of the term, resident, mailbox,
  statepoint, and binding authorities. ADR 0045 distinguishes process-owned
  apply from process call and isolated eval without claiming production
  adoption; its focused plan owns implementation sequencing and bridge
  deletion.
- [x] Inventory every execution-word holder, detachment boundary, process
  ingress and control frontier, native publication entry point, and unsafe
  boundary. Give each temporary bridge one owner and the deletion row below.
  The [runtime unsafe boundary inventory](../design/runtime-unsafe-boundary-inventory.md)
  records the replacement-unsafe portion and its fresh evidence gates. The
  [native publication and binding frontier inventory](../design/native/native-publication-frontier-inventory.md)
  applies [ADR 0042](../decisions/0042-native-execution-products-and-generation-bindings.md)
  and the [native execution contract](../design/native/native-execution-contract.md)
  to the generated-code half of that row.
  The term and process inventories are frozen and integrated by their packets.
  Their records are the
  [execution-word holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
  and the
  [process ingress and control frontier inventory](../design/process/process-ingress-control-frontier-inventory.md).
  The native publication and cross-cutting unsafe inventories are frozen and
  integrated by their independent packets. Production consumers and the open
  joins recorded by these inventories remain later work; they do not keep this
  inventory item open.
- [x] Amend ADRs 0013, 0024, 0028, 0034, and 0038 through ADRs 0041, 0042,
  and 0044 for the selected term, native product, and text-ownership contract
  corrections.
- [x] Close the process authority contract through
  [ADR 0043](../decisions/0043-join-pid-admission-resident-and-transfer-authority.md),
  which amends ADRs 0014 and 0022 without claiming production adoption. It
  selects pending-spawn admission, stable arrival, exhaustive resident kinds,
  typed host child admission, exhaustive substrate-query authority,
  `ProcessServices`, queue-consuming `RunLease`, per-sender-target ordering,
  wake, park, close, consuming quiescence, owner-granted transfer, and pinned
  final-thread terminalization while leaving physical directory and
  optimization layouts open. Apply ADR 0009 afresh to the replacement arena,
  resident transfer, and generated ABI before their production adoption.

### C1: make the word, heap, roots, and first families authoritative

RegionSet convergence uses these review boundaries:

- [x] Slice 1, `Contracts and layout proof`, freezes process-owned replacement,
  three nonwrapping clocks, compact tuple and cons arithmetic, root-group and
  publication semantics, current default and `unsafe-arena` layouts, and lazy,
  48-byte inline, and 64-byte inline replacement arithmetic. It changes no
  production path and cannot mint `AttachedUnique`. The reproducible packet is
  [term RegionSet contract and layout proof](../perf/experiments/term-region-set-layout.md).
- [x] Slice 2, `Compact backing and root identity`, implements
  `CompactTupleConsBackingV1`, a retained O(1) exact-start and shape index in
  `SealedFragmentSegment`, and opaque `RootId` values within one move-only
  `RootGroup`. It cannot mint `AttachedUnique`. Structural seal normalizes
  dense one-based segment IDs, retains a two-bit start-kind index, and returns
  its 592-byte report outside the proof and lifecycle. The lifecycle consumes
  the proof into the bounded 512-segment, `2^24`-word-stride backing without
  copying or swizzling payload words. It mints the complete nonempty group
  after the VM-wide Fragment generation and before registration. Owned root
  IDs bind a weak protocol-domain stamp, that generation, and a nonzero
  ordinal. Private resolution rejects cross-domain and cross-generation IDs
  before ordinal lookup and rechecks the retained exact start and shape without
  allocation, locks, registry lookup, atomics, or a weak upgrade. A stale ID
  keeps neither domain state nor backing alive. Backing, group, manifest, and
  registration retire as one lifecycle unit, while the cold report remains
  absent.
- [x] Slice 3, `VM domain and publication ownership`, implements
  the VM runtime-owner group's one-shot `TermDomainState` claim in
  `Environment`, one non-cloneable term lease per scheduler, and cold
  `TermPublicationGuard`. Closing nonblockingly seals new admission. Every
  guard borrows its scheduler lease, establishing the post-5b rule that each
  scheduler drains its guards, `ProcessHeap`, embedded `RegionSetOwner`, and
  local term stores before releasing that lease. The final lease terminalizes
  the term domain exactly once before identity terminalization.
  `TermDomainState` never owns, discovers, or projects a process RegionSet.
  This slice cannot mint `AttachedUnique`.
- [x] Slice 4, `Term-only guarded append-only attachment, projection, and read
  scan`, joins one private move-only owner, its publication marker, two stable
  prototype direct spaces, and a lazy cold directory. Its guarded transaction
  performs all fallible preparation before publication, consumes one
  `UniqueAttachmentCandidate` into a boxed sole-owner Fragment payload,
  publishes one complete occupied state, then commits the slot cursor and
  mints a move-only nonowning `AttachedUnique`. Rejection retires the candidate
  once without changing slot or generation clocks. Postpublication guard
  release cannot unwind; detected telemetry corruption or control-lock poison
  becomes sticky inconclusive without changing authority. Borrowed projection
  revalidates target, slot, attachment generation, Fragment identity, packed
  bounds, exact start, and shape. Its allocation-free immediate tuple-and-cons
  scan follows local references through the same backing and supports
  nonrecursive traversal. It has no mailbox or public constructor, typed full
  scan, retirement, reuse, or sharing policy. Physical `ProcessHeap` embedding
  stays in the atomic 5b replacement, with no optional or parallel sidecar.
  The current 128-byte owner is a semantic prototype, not a placement
  candidate: inline it makes `Process` 864 bytes, while one placement box or a
  split direct/cold model requests 872 bytes in total. The inhabited proof
  records a 24-byte slot state, 128-byte payload, 56-byte capability, and
  40-byte borrowed projection. Its two-slot-page one-root fixture requests 265
  cold bytes across a 16-byte directory backing, 48-byte page, 128-byte
  payload, and 73-byte Fragment backing. The physical total has seven live
  allocations, including the Fragment backing's four allocations exactly
  once. Its lifecycle snapshot is an overlapping equality check, not an
  additive row. Empty owners request no backing.
  Checked 10K and 100K prototype density is linear at 1,280,000 and 12,800,000
  inline bytes with zero empty backing. A 5b selection must keep
  exactly one thin eight-byte inline handle, request at most 40 out-of-line
  bytes if empty total may not exceed the current 784-byte process, allocate no
  empty direct or cold backing, use at most one placement allocation, bound
  direct and cold depth at two and three, and perform zero direct-path `Arc`
  operations. A 40-byte compact fixed-backing core passes those numeric limits
  but remains rejected because it cannot grow to arbitrary BEAM objects. The
  independent resident-mailbox layout packet is complete and does not select
  owner placement.
- [x] The compact Slice 5b storage-kernel tournament retains the full 24-byte
  exact-domain marker and existing higher-ranked owner callback. B4 keeps a
  separate 32-byte owner core plus one unified backing as the falsification
  control. B5 starts one coallocation with the same 32-byte marker and header
  and remains the leading hypothesis. Both request 40 empty bytes including
  the process handle. A safe checked planner proves exact direct-word and
  cold-slot semantic limits, section offsets, padding, platform rejection, and
  reconstructible layout signatures. Property tests prove dense and packed
  exact-start equivalence; a semantic relocation oracle proves pre-swap
  failure conservation and address-independent receipts. Candidate reports
  distinguish proved, projected, unproven, and disproved properties. The
  packet proves no raw allocation, provenance, partial initialization, drop,
  deallocation, old-address lifetime, allocator residency, or production
  constructor. It rejects an ADR 0009 representation fork. No current ADR
  authorizes the kernel. The next coordinated ADR 0041 amendment must
  explicitly extend ADR 0009's narrow ADR 0013 canonical-kernel exception and
  reconcile canonical words with separate ownership before the complete Miri,
  property, fault, allocator, density, relocation, projection, and workload
  matrix. The reproducible packet is the
  [compact RegionSet storage-kernel tournament](../perf/experiments/term-region-set-storage-kernel.md).
- [x] Slice 5a packet one implements the representation-neutral category seal:
  one exact allocation, category-major ranges, one mutable enumeration,
  aggregate inbox front and back placement, and retained typed zero proofs.
  Production holders remain `Term` and the legacy adapter consumes the verified
  allocation without copying its slot list.
- [x] Slice 5a packet two binds that seal to a fresh invariant
  `CompatibilityRootScanGrant<'scan>` minted only inside an HRTB callback from
  the scheduler's exclusive process, task, and heap split. The paired
  `RegionRootAdmission<'owner, 'scan>` exclusively borrows the exact owner and
  shallow-validates each `ExecutionWord` against its term domain, owner
  generation, unchanged lexical scope epoch, and exact starting locus. The
  one-shot verified inventory cannot escape, cross a thread, trace interiors,
  or grant quiescence. Current native statepoints reserve active, suspended,
  and parked-parent subkinds under separate current-native and parked-parent
  zero proofs. Production cannot construct `Dynamic`; a future parked parent
  may expose only a compact process-owned execution-word spill. Production
  holders and `LegacyRootsetAdapter` remain `Term`, so this packet pulls
  neither 5b heap replacement nor 5c trace and reuse authority forward.
- [ ] Slice 5b atomically replaces `LegacyRootsetAdapter`, safe young and old
  vectors, old `HeapRegions`, parallel manifest storage, all V1a holders, and
  the resident mailbox schema. It never retains the owner as an additive
  sidecar. Runtime and public installation use heap copy and cannot mint or use
  `AttachedFragment`.
- [ ] Slice 5c supplies the complete major or explicit full trace, typed
  quiescence, receiver-exit cleanup, retirement and reuse, and density
  evidence. Single-root and tiny-backing measurement must pass before this
  slice opens public and inbox zero-copy attachment. V1a completes only at the
  end of 5c.

- [ ] Replace running and stopped `Term` storage with the private
  `ExecutionWord` across interpreter X and Y banks, stacks, process roots,
  scheduler banks, compact spills, exit records, messages, and continuations.
  No such container may have term-family drop glue.
- [ ] Make `RegionSetOwner` the lifetime owner for process blocks, attachments,
  literals, and exact external leases. Give each remaining family an explicit
  owner-level descriptor and scanner; reject any container that can hide a
  process pointer from rewriting.
- [ ] Complete V1 for interpreter lists and tuples across constructors,
  projection, comparison, hash, format, ETF, minor and major relocation, and
  every literal, public call, process message, scheduler, thread, VM, and other
  non-native carrier those migrated families reach. No reached carrier may
  fall back to `OffHeapTerm`.
- [ ] Implement the minimum unique Fragment build, seal, transfer, and heap-copy
  installation path in slice 5b. Keep runtime and public attachment closed
  until slice 5c supplies the complete tracing, quiescence, receiver-exit,
  retirement, reuse, and density proof. Convert process messages, every
  term-bearing signal and cross-scheduler record, staging and reply cells, and
  parked fiber multi-call replies and server-down reasons exhaustively to the
  move-only `DetachedTerm` protocol. Resident mailbox values use only
  `Heap(ExecutionWord) | AttachedFragment(AttachedFragmentRoot)`.
- [ ] Account for descriptor registries and children; persistent HAMT nodes,
  roots, Fragment backings, caches, snapshots, and `Arc` operations; queued
  detached carriers and attachment tables; resume recipes; large nested HAMTs;
  and deep signal and mailbox backlogs. The resident-mailbox subpacket selects
  the direct closed value at 16 bytes and the complete common entry at no more
  than 32 bytes, with zero indirections and placement allocations for both
  arms. The remaining physical-owner and drain accounting keeps this item open.
- [ ] Convert trap and native completion to owned results or consuming resume
  recipes, fiber eval result/reason/stacktrace to exact owned completion, and
  mailbox await to one process-owned move-only recipe. Prove every match,
  timeout, interruption, cancellation, process-exit, install-failure, builder
  rollback, completion, and drop terminal exactly once. Zero process-word roots
  do not imply zero detached ownership.
- [ ] Keep one safe backend with the identical word and public contract. Put
  the replacement arena and collector unsafe behind the required crate feature
  and produce fresh evidence rather than inheriting evidence from the old
  arena.

### C2: make Fragment the only generic detached graph

- [ ] Complete the canonical exact Fragment authority from V1a's unique path
  through the full RA-2 lifecycle for mutable builders, unique and explicitly
  shared sealed owners, attached owners, integrated owners, and retirement.
  Each transition preserves exact root offsets, attachment identity, and
  exactly-once external manifest release.
- [ ] Complete V2 by reusing V1a's carrier and completion laws for remaining
  literals and public-owned families plus spawn, host ingress, distribution,
  timers, ETS, persistent terms, native inboxes, sockets, resource-retained
  state, term-valued configuration, and every other inventory-named durable
  `OffHeapTerm` owner. Process messages, signals, cross-scheduler records,
  trap/native completion, and the named fiber fields are already V1a.
- [ ] Preserve sender observation, selective-receive ordering, escaped nested
  subterms, exact root offsets, and exactly-once external manifest release.
  Shared fragments remain immutable; integration cannot mutate shared owners.
- [ ] Retain attached fragments by default. Prove integration and retirement as
  lifecycle transitions, but leave chunked construction, segment layout and
  adoption, inline placement, seal-time swizzling, and integration thresholds
  to measured continuation policy.
- [ ] Extend the same ownership and memory ledger to each C2 durable owner and
  measure sharing, integration, adoption, and placement policy without
  weakening the V1a bounds or double-counting shared backing.
- [ ] Keep public Rust ownership natural through `OwnedTerm`, branded borrows,
  and call fragments. Async or dirty escape performs one explicit owned
  conversion and never leaks a process-heap borrow.
- [ ] Complete V3: replace the old `unsafe-arena` implementation with the new
  flat-region authority, run safe-versus-arena property and behavior proofs,
  pass full collection and density packets, amend the governing ADRs, flip the
  default, and delete the old list, tuple, slab, ledger, and generic detached
  paths in the same migration series.

### C3: integrate one resident, ingress, wake, and transfer authority

[ADR 0043](../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
closes this section's logical contract. C3-D1 has adopted the fresh-birth prefix:
one `PidDirectory` now reserves `+P`, mints a nonwrapping PID, installs a private
generation-stamped `ArrivalCell`, and carries that move-only reservation through
process-table or scheduler-wired host installation. Liveness and routes are
projections of that cell, pre-wiring route fill is exact-generation and one-shot,
pending-spawn activation publishes exact-generation `Active` before its
stealable queue token, file-device PID replies wait for scheduler publication,
and migration retains the generation. The current production cell value is
measured at 48 bytes on 64-bit Linux, excluding allocation and hash-map costs;
the selected complete shadow cell remains 128 bytes and the 10K/100K density
packet stays open. The C3-D2 exact-route and source-restoration foundation is
also present as a process-layer precursor. The same cell now
models nonwrapping route epochs and exact `Active -> Moving -> Active`
capabilities while retaining one producer and `+P` reservation. One coherent
resolution carries the exact PID, directory generation, route epoch, routed
state, and stable producer. One total packed-state decoder rejects reserved
encodings and invalid field combinations without panicking. Feature-gated
counters bind each successful begin to one exact destination activation,
source restoration, or matching-generation terminalization. Each
terminalization separately classifies cleanup as won, already terminal, or
inconclusive, and sticky saturation makes dependent conservation inconclusive
rather than silently wrapping. Observational snapshots grant no authority.
Production staged delivery now checks physical residency first. A miss performs
one coherent resolution, stages only through its producer, and posts one typed
wake retaining the same observation. Receivers re-resolve, restamp superseded
routes before action, buffer exact transit records by `ExactRouteKey`, and fail
closed on terminal relations. The raw lane remains for coordination and
external-completion wakes. The current scheduler handoff still uses a named
compatibility adapter, never publishes `Moving`, and retains
`MigrationOverride`. Resident flight, the final arrival and wake frontier,
`Closing`, persistent `Dead`, reuse, lookup pins, reclamation, boxed residents,
run leases, and consuming owner-granted transfer remain later packets.

- [x] Cut over cross-owner send, signal, alias, immediate-DOWN, system-task,
  hard-purge exit, and normal or dirty Rustler NIF delivery to one exact route
  transaction. Keep same-owner delivery resident-first with no shared lookup,
  and require receiver re-resolution before every exact wake action.

- [ ] Implement the complete generation-stamped PID directory lifecycle:
  vacant, reserved, pending spawn, active, moving, closing, dead, reuse, route
  exhaustion, and reclamation. `ArrivalCell` remains stable while admission is
  valid.
- [ ] Replace split process, task, route, home, membership, and migration
  ownership with one scheduler-local boxed resident and one queue-membership
  authority. Cover pending-spawn, BEAM-task, taskless, native, Rust-host, and
  fiber kinds. Local send and execution do not touch a shared ingress line.
- [ ] Extract the narrow `ProcessServices` boundary before flipping resident
  storage. Registry, timer, resource, distribution, host, code, and topology
  services cannot mint resident, ingress, close, or transfer authority.
- [ ] Replace `SpawnChildFactory` and its split initialization, linking, reply,
  lease, and reap bridges with one exact typed transaction from private
  reservation through seating, activation, initialization, claim, or close.
  The constructor cannot receive unrestricted `&mut Scheduler`, and cleanup
  can span an already active child without becoming a second lifecycle.
- [ ] Replace raw substrate-query home routing with exhaustive typed effect,
  lifecycle, identity, VM-service, resident-inspection, and fanout operations.
  Bind each accepted request to an exact query generation and one terminal
  reply across movement, cancellation, close, and teardown.
- [ ] Make `RunLease` the exclusive borrow for interpreter execution, GC,
  yielding BIFs, native activation, inspection, close, and transfer
  quiescence. Minting consumes or withdraws queue membership and release
  republishes at most one token. Specialized Rust hosts and fibers may remain
  pinned owners of external payloads, but cannot own a parallel BEAM resident
  lifecycle or enter movable flight.
- [ ] Wire owner grants and `DemandCell` into real scheduler selection. Cover
  pull, push, fresh placement, and offline evacuation, with bounded non-failing
  recovery, consuming quiescence and grant capabilities, and no thief-selected
  resident removal. Final-thread owners terminalize and destroy pinned
  attachments before exit; generic recovery handles only movable residents or
  post-terminal cleanup.
- [ ] Join message and signal arrival, host and distribution ingress, timers,
  ports, traps, native completion, wake publication, scheduler control, source
  activity, migration control, close, and VM teardown before runnable
  publication. Prove per-sender-target FIFO across path changes,
  drain-before-park, and no stranded work without imposing global wall-clock
  order between unrelated senders.

### C4: integrate production text and binding lifetime

- [x] Implement artifact-key-v2 selection with manifest-v1. Require exact
  `NativeExecutionProduct` equality before the manifest's one
  `ArtifactAbiRequirements` record is checked against the complete concrete
  provider tuple. Compare every current key dimension through the same tuple.
  Treat key-v1, absent, stale, inactive, and unsupported products as typed
  non-native fallback; fail malformed or duplicate exact current products
  before partial registration.
- [x] P1: implement the inactive safe loader for one complete
  `StaticModuleArtifact` emitted by the existing `ObjectModule` seam. Join the
  object to its manifest, require the exact 64-bit little-endian x86_64 ELF
  target, and use pinned low-level ELF APIs to close the exact header and file
  envelope, current section-type allowlist, one primary symbol and string
  table, one header string table, every symbol, and every raw `SHT_RELA`
  record before mapping. Reject dynamic and alternate tables, other relocation
  formats, malformed tables or strings, aliases, unsupported symbol metadata,
  undefined, common, and zero-size allocated or owned ranges. Admit exactly
  one local default-visibility `STT_FILE` at `SHN_ABS`, with zero value and
  size and the producer filename `dreamvm-{artifact digest}.o` derived from
  the joined manifest; reject every other reserved-section symbol. Admit only
  `.text*`, `.rodata*`, and the exact local 32-bit PC-relative relocation
  subset. Require each `SHT_RELA` table to link the primary symbol table, carry
  nonzero admitted text `sh_info`, and be consumed one-to-one by the
  high-level plan. Build
  layouts from a nonzero power-of-two target page size. Reject any zero,
  non-power-of-two, or above-page `sh_addralign`. Before creating or writing a
  map, validate the complete relocation plan: require checked
  `offset + 4 <= code_size`, the source-section field end within its extent,
  and the mapping-relative four-byte slice within text. Build separate text and
  material maps read-write. Before the first copy or write of any kind, verify
  every actual map base against the target page alignment and every checked
  `base + section_offset` address against its section alignment. Seal text
  read-execute and material read-only, record cache and pipeline disposition,
  drop all object and layout scratch, and move the maps by value into an
  unpublished draft. Prove every P1 failure terminal, no read-write-execute
  interval, and real OS absence after the final lease. Count maps and mapped
  bytes into distinct live, proven-drop, or unconfirmed-unwind terminals, and
  never infer `munmap` success from a caught panic. Compile the real pipeline
  call only for x86_64 Linux outside Miri and return `UnsupportedHost`
  elsewhere. Mutate one
  relocation to
  `code_size - 1` while its four-byte field remains inside the whole map,
  independently mutate a field across its source-section extent, and mutate
  zero, non-power-of-two, and above-page alignment plus an overflowing layout
  input. The current backend arena cannot be relabeled as independent
  ownership.
- [x] P2 accounting precursor: delete the P1 process-global test counter
  mutex, serial lock, atomic scalar mapping provenance, provenance type, and
  exhaustion error. Route every loader event through one private caller-owned
  physical-owner accounting scope retained by temporary owners, maps, and the
  unpublished draft. Update related fields under one lock, expose a consistent
  snapshot with sticky saturation, reject conservation claims after precision
  loss, record physical draft construction before the fallible construction
  checkpoint without labeling it a successful load, preserve normal-drop and
  contained-unwind terminal meanings, and prove attempt, draft, map-count, and
  mapped-byte conservation through draft-to-artifact transfer plus two-scope
  isolation. The scope is observation metadata only: it carries no VM identity
  and is absent from manifest, load facts, and content equality. P3 may root
  one scope per VM; a future host-shared
  store may replace the observer policy without changing the P2 content schema.
- [x] P2: seal a VM-neutral closed `TextArtifact` with exact product,
  definition, text, material, target-page, requested and verified alignment,
  content, aligned logical, page-rounded mapped, padding, protection,
  canonical descriptor and key payloads, every boxed inventory, both inline
  owners, source-map, relocation, temporary-object, P1 build-scratch peak, P2
  seal-scratch peak, cache, pipeline, and platform-unwind accounting. Require
  minimal aligned section placement and minimal page rounding. Do not add
  material or relocation classifications on top of mapped content. Combine
  non-overlapping P1 and P2 transient peaks with `max`, and type opaque
  container, allocator, reference-count header, shared observer allocation,
  RSS, page-table, and kernel costs unavailable. The public
  `TextArtifactDescriptor` is declared data, not physical authority. Before the outer `Arc`, join every extent and
  coordinate to immutable draft facts and actual map lengths, and revalidate
  material digests and patched bytes. The initial product closes only exact
  same-artifact text relocations and fails closed on a field that crosses its
  source definition or section, section targets, cross-kind or data edges,
  externals, unwind sections, unknown allocated sections, and arithmetic
  overflow. Expose no public raw pointers. `LegacyOwningAbi12` records typed
  `NotRegisteredForProduct`; a later registered table must be artifact-owned
  and deregistered before unmap. Report final-owner drops, proven map and
  mapped-byte drop completion, and unconfirmed unwind terminals, not a
  fictional fallible `Drop` result, and mark RSS, allocator, page-table,
  and unavailable kernel costs explicitly unavailable.
- [x] P3 prepared-build prerequisite: join the complete canonical persistent
  key, closed definition closure, and existing consumer plan in one private,
  move-only `PreparedTextArtifactBuild`. Declare exact definition, local
  binding, recipe-member, rejection, and identity-payload dimensions with
  checked arithmetic while keeping text-map, material-map, and sealed-metadata
  extents typed unavailable until object inspection. Static emission consumes
  the prepared value once and cannot replan it. This value supplies no clone,
  facade export, VM or store owner, map, binding, publication, address, or
  invocation authority.
- [x] P3 store-free runtime-identity prerequisite: pair the generated runtime
  expectation with independently observed live code-affecting features, then
  bind canonical profile and archive provenance from the selected bundle.
  Finalize only after the actual capability-gated BIF table exists, using the
  canonical helper and BIF ABI producers. Retain the exact value in the shared
  scheduler `Environment`. Generic or inexact composition retains no plan.
  Nonzero count and physical-memory fields make missing and zero limits
  unrepresentable, cross-capacity relationships are checked, no `Default`
  exists, and this prerequisite alone deliberately leaves the plan
  unselected. Conservative pre-build mapped-byte and metadata-byte
  declarations, aggregate reservation arithmetic, overflow checks, the
  VM-local store, and P4 remain absent from this prerequisite. It adds no
  store, lookup, singleflight, compiler, map, publication, invocation, cap
  value, behavior activation, or legacy-hook change.
- [x] P3 corpus-evidence prerequisite: reuse the exact boot population and
  runtime identity resolver, merge sorted named BEAM roots and relative lists,
  and traverse every keyed module through the real prepared build, object
  emission, P1 load, P2 seal, and final drop. Retain canonical input and
  content hashes, typed terminals, exact declarations and actuals, lifecycle
  accounting and conservation, exact provider/compiler and typed path-free
  build/host provenance, unavailable dimensions, duplicate parseable module
  generations, load-order and unique-key distributions, and a checked
  conservative phase ledger for high-water arithmetic. Fail closed on
  incoherent row shapes, path aliases, symlink components, and missing required
  candidate actuals. Unavailable build, host, or page evidence prohibits an
  exact high-water result. The command is
  feature-gated tooling and supplies no runtime owner, store, cap, binding,
  publication, or invocation route.
- [x] P3 production-envelope prerequisite: capture the complete pinned OTP
  installation plus one generated application through the corpus command.
  Select fixed per-artifact declarations and VM-local byte ceilings from that
  evidence. Treat in-flight and waiter ceilings as explicit conservative
  admission policy because the corpus is sequential and measures neither.
  Derive the reachable total-joiner ceiling from in-flight builds times
  per-build fan-in, and apply checked zero-allocation reservation arithmetic.
  Preserve interpreter fallback for the observed object-emission gaps and all
  future refusals. Keep RSS, allocator, page-table, kernel, parser-container,
  seal-container, and shared-observer costs explicitly unavailable. The
  selected values grant no store, allocation, compiler, map, binding,
  publication, invocation, or legacy-hook authority. The evidence and exact
  limits are recorded in
  [the production-envelope run](../perf/runs/native-text-production-envelope-2026-08-09.md).
- [ ] P3: add one bounded, non-evicting, VM-local text owner rooted once in the
  shared scheduler `Environment` through a lower-layer opaque owner. All
  schedulers in that VM share it. Its key remains VM-neutral and
  generation-neutral: identical current and old candidate bytes may share one
  artifact inside one VM, while separate VMs retain separate stores, maps, and
  provenance. Admit a raw-BEAM request only with canonical runtime identity and
  conservative pre-build mapped-byte and metadata-byte declarations. Reject
  placeholder identity and post-build-only admission. Keep a same-key
  construction join nonblocking for a scheduler, with interpreter fallback
  while the artifact is unavailable. Close admission before term-domain
  shutdown. P3 grants ownership and deduplication only: it has no entry address,
  `BindingOpen`, publication, invocation, or authority to alter the current
  per-scheduler compile and map path. Host-wide sharing and eviction remain
  continuation work.
- [ ] P4: mint a durable committed-generation seal only after the complete
  scheduler transaction. Mint a non-cloneable, one-shot `BindingOpen` late for
  one sealed callable current or old generation. Consumption revalidates the
  binding table, VM, generation, lifecycle, route, exact product, and runtime
  fingerprints before atomically publishing a complete binding.
- [ ] Make `CodeBinding` the exact VM module-generation authority for literals,
  imports, helpers, dispatch, epochs, statepoint schema, and its text lease.
  Give current and old separate bindings even for identical source bytes.
  Active generated activations, helpers, suspended continuations, parent
  continuations, exits, and statepoints retain typed binding leases.
  Interpreter and feature-off local-fun invocation instead retains its exact
  callable-generation execution lease without manufacturing a native binding.
- [ ] Route ordinary loader publication, external-fun decode, host apply, spawn
  intent, explicit code operations, low-level VM and erly host entry, retained
  AOT discovery, dynamic JIT, reload, and late compilation through one exact
  binding transaction or make the entry point incapable of native
  publication.
- [ ] Prove current and old local calls, external and dynamic current calls,
  reload, soft and hard purge, tracing, deoptimization, shutdown, stale
  publication, generation and binding-open exhaustion, linked AOT, dynamic
  JIT, two identical-byte generations in one VM, and identical text candidates
  in separate VMs.
- [ ] Delete `LegacyPerHookBindingV1` only after a real opened binding covers
  every publication route and exact leases cover active and suspended uses.

P1 through P4 remain strictly ordered. The private inactive P1 loader, P2
closed artifact, store-free P3 prerequisites, offline corpus evidence command,
and inert production envelope are now implemented. The
earlier C4 A+B product/key/manifest and static-selection slice alone
establishes none of these ownership packets. P1, P2, and the P3 prerequisites
use safe APIs, add no Cargo feature, and grant no invocation or publication
authority. The exact runtime identity exists only as inert VM composition
state. Fixed production byte caps, conservative admission count caps,
pre-build mapped-byte and metadata-byte declarations, and checked aggregate
reservation arithmetic are inert inputs. The P3 VM-local store and P4 remain
later. Production activation
requires representative lifecycle and performance evidence, a separate
decision, feature-off interpreter coverage, and fresh ADR 0009 evidence for
the unsafe execution boundary actually selected. Linked process-image text
stays in the legacy bridge and cannot become a `TextArtifact` through a
raw-pointer wrapper.

Until P4 supplies a real binding open, the default hook keeps
`LegacyPerHookBindingV1` and its current per-scheduler compile and map behavior.
P3 must not run beside that hook and duplicate the same work. Canonical runtime
identity, evidence-backed byte caps, conservative admission count caps,
pre-build mapped-byte and metadata-byte declarations, and checked aggregate
reservation arithmetic exist only as inert VM composition state. They do not
create a store or change current behavior. Fun terms retain VM and generation
identity,
never an `Arc<TextArtifact>`; dormant clone and drop pin neither
callable-generation nor native binding leases. Invocation acquires the
callable-generation execution lease universally. Only generated execution
additionally consumes P4 `BindingOpen` when publication is needed and retains
`CodeBindingLease`; native miss or refusal falls back to the interpreter
without a partial binding.

### C5: complete one production native semantic vertical

- [ ] Require a later ADR before generated publication. That ADR must select
  one complete `ExecutionWord` native product with its exact ABI major/minor
  and runtime, code, and frame provider tuple; canonical durable statepoint
  fingerprint and verifier; persistent product discriminant; and fresh
  ADR 0009 evidence for the replacement unsafe boundary.
- [ ] Replace test-only compiler evidence with canonical data-only CFG,
  effect, liveness, source, and compiler execution IR authorities. AOT and JIT
  consume the same versioned statepoint schema and verifier.
- [ ] Implement the scheduler-local running bank, compact activation spill,
  `StatepointDescriptor`, `ExecutionState`, and exhaustive typed exit records.
  Publish only descriptor-selected values, then join them to `RootInventory`
  for forced moving collection.
- [ ] Cover return, continue, yield, suspend, raise, deopt, stop, takeover,
  migration, and re-entry; exact effect preparation and commit; reductions;
  interrupts; panic containment; exceptions; tracing; reload; and arbitrary
  migrated inputs without replaying committed work.
- [ ] Run one real `.beam` `gen_server` request and reply vertical through
  send, receive, wait, allocation, forced moving GC, exception, yield,
  suspension, migration, tracing takeover, and a Rust helper.
- [ ] Extend that same vertical through one nested non-tail call, one tail call,
  and same-process re-entry. Re-entry publishes and unwinds the parent into a
  process-owned continuation before child dispatch; child GC, yield,
  migration, exception, and tracing takeover preserve and resume the parent
  under the same process authority.
- [ ] Admit only exact certified definitions. Compare complete logical state
  with the independent interpreter and compare BEAM-visible behavior with
  pinned OTP before expanding native coverage.

### C6: delete bridges, integrate evidence, and cross the checkpoint

- [ ] Satisfy every evidence row and delete every core bridge named below.
  Remaining legacy families are explicit owner descriptors only; interpreter
  fallback for uncertified definitions is a retained tier, not a bridge.
- [ ] Update crate scopes, ADRs, architecture docs, Rust interop guides,
  generated-code inspection, performance status, and the active frontier to
  describe production behavior.
- [ ] Run focused checks and `just gate` for each self-contained commit. Run
  one full `just preflight` after the integrated deletion series, not as an
  iteration loop.
- [ ] Run the quiet-host baseline only after the retained structural changes
  make a new baseline meaningful. Use structural and hardware counters for
  loaded-host iteration before that point.

## Evidence and bridge-deletion matrix

A bridge may exist only while it is monotonic, family-specific, counted, and
owned by a deletion row. A growing generic compatibility layer stops the wave.

| Boundary | Required production evidence | Core bridge or ceiling deleted | Evidence status |
| --- | --- | --- | --- |
| Execution word | Layout and provenance properties, invalid-word rejection, complete holder inventory, zero clone and drop counters in running and stopped movement | Owning `Term` in VM storage, ambient allocation mode, address-bit ownership, term-family movement dispatch | Encoding and build-authority precursors exist; production use is missing. |
| Lists, tuples, heap | Real fixtures, OTP differential, minor, major, and full moving GC, exact rewrite poisoning, safe-versus-arena differential, allocator and pause counters | Old cons slab, shared-cons flag, tuple owner arm, tuple and stable-box ledgers, old constructors and scanners | Root inventory and family bridge exist; V1 through V3 are missing. |
| Fragment and public roots | Complete builder, seal, share, attach, integrate, and retire lifecycle; exact root-offset and manifest conservation; exhaustive V1a process and completion carriers; remaining C2 durable owners; large nested HAMTs and deep backlogs; descriptor, persistent-store, backing, cache, snapshot, `Arc`, queue, attachment, and recipe accounting; accepted resident-mailbox size and indirection bound; selective receive; nested escaped subterm; cancellation; stale owner; compile-fail borrow escape | Generic graph-shaped `OffHeapTerm`, repeated cross-home graph materialization, copied call-arena terms | Shadow fragment and borrow evidence exists. The mailbox layout packet accepts a 16-byte value, a common entry bounded at 32 bytes, and zero indirections and placement allocations. Canonical production authority, complete boundary adoption, and the remaining memory ledger are missing. |
| PID and resident | Loom lifecycle and reuse, fault injection, one-owner conservation, safe transfer proof, local-path counters, process-density slopes | Split process and task owners, duplicate home and route keying, by-value resident transfer | The production process layer joins nonwrapping PID, `+P`, private generation, liveness, route, migration retention, route epochs, coherent exact route resolution, and destination or source movement outcomes. Segmented lifecycle, scheduler movement adoption, reuse, resident, and transfer proof remain missing. |
| Ingress, wake, transfer | Sender-target ordering across path changes, drain-before-park, close and offline races, no stranded work, FIFO and priority fixtures, balancing counterfactuals | Thief-popped migration, Boolean or duplicate wake meanings, stale scheduler producer lookup | Fresh publication, pre-wiring route fill, process-layer route epochs, exact producer selection, and receiver-classified delivery wakes use one generation-stamped cell. Scheduler movement and raw PID controls still use compatibility routing and `MigrationOverride`. The final arrival and wake frontier, close, transfer adoption, and remaining bridge deletion are missing. |
| Text and binding | Real independently reclaimable text and material maps observed by the OS; safe closed-object subset validation; nonzero power-of-two target-page and bounded section-alignment admission; isolated-child actual map and section alignment before the first copy or write of any kind; source-definition `code_size`, source-section extent, and mapping-relative text-map bounds for every relocation field; read-write construction followed by read-execute and read-only seal; exact mapping, build-scratch, relocation, metadata, cache, pipeline, and unwind ledger; key-v2/manifest-v1 classification; exact-product-before-prefix validation; load-agnostic counters; feature-off interpreter and fresh activation evidence; bounded VM-local store conservation; separate identical-byte current/old bindings; reload and purge matrix; stale publication; two-VM identity with distinct store and binding isolation; stopped-token density | `LegacyPerHookBindingV1`, per-scheduler compilation and text caches, raw handle lifetime, raw-address lifetime registry, retirement graveyard | ADRs 0042 and 0044 close the contract and the shadow lifetime protocol exists. Static selection and the private inactive P1 safe loader prove raw ELF64 closure, one-to-one relocation consumption, sealing transitions, by-value mapping ownership, fault cleanup, and real OS reclaim. P2 adds isolated saturating physical-owner accounting plus the VM-neutral `TextArtifact`, canonical descriptor, closed relocation graph, exact content ledger, and final-owner reclaim evidence. Store-free P3 prerequisites add one exact move-only prepared-build handoff, exact runtime identity, representative corpus evidence, fixed declarations, and checked reservation arithmetic. The store, opened bindings, production adoption, and activation evidence remain missing. |
| Statepoint and roots | Descriptor mutation rejection, exact dynamic root and spill counters, forced movement, arbitrary inputs, all typed exits, panic and failure injection | Permanent 1,024-word process X widening, broad allocation-extent scanning on admitted code, untyped frame status paths | Static schema precursor exists; runtime certificate and consumer are missing. |
| Calls and re-entry | Nested and tail call fixtures, parent and child moving GC, yield, migration, exception, tracing, reload and purge while retained | Machine-stack-bound semantic continuation, bespoke recursion and re-entry status, whole-region replay | Detailed protocol is selected; same-process parent continuation is not implemented. |
| Correctness and density | Independent interpreter state differential, real pinned-OTP differential, 10K and 100K process rows, safe-host increasing counts, one-VM and two-VM memory | Additive shadow owners and fixed per-process native storage | Several component packets exist; the integrated packet is missing. |
| Unsafe and integration | Fresh ADR 0009 evidence for arena, resident transfer, and generated ABI; sanitizer or equivalent checks; final gate and preflight | Superseded unsafe arena and migration justifications | Existing unsafe evidence does not certify the replacement boundaries. |

The following are allowed beyond the checkpoint and are not core bridges:

- family-specific owner descriptors for term families not yet migrated;
- the identical-word safe heap as an algorithmic reference backend;
- interpreter execution for definitions without a native admission
  certificate; and
- VM-local text ownership before host-wide sharing and eviction.

None may reintroduce owning values into execution storage, generic graph
detachment, duplicate resident authority, or raw-address code lifetime.

## Six dependency waves

### Wave 1: contract closure

The integrating maintainer settles the copyable-word correction, schema
versions, ADR changes, holder and frontier inventories, and the evidence and
deletion ledger. Lanes may add read-only inventories and tests, but no
production constructor, resident, or native emitter changes before the
contracts agree.

### Wave 2: independent prerequisites

The term lane joins `RootInventory`, `RegionSetOwner`, manifests, and the safe
backend without changing constructors. The process lane maps every production
ingress, wake, lifecycle, and control frontier against current records. The
native lane turns compiler facts into persistent canonical inputs while the
code-lifetime lane proves ADR 0044 P1 and P2, an independently owned backend
text unit, real OS reclaim, and the exact artifact ledger. These tasks do not
share representation kernels.

### Wave 3: exclusive term and fragment production vertical

One owner changes the execution-word, heap, collector, and fragment kernels
through V1, V2, and V3. Other lanes may continue non-overlapping process,
compiler-fact, lifetime, fixture, and measurement work. No other worker edits
term encoding, constructors, root traversal, fragment representation, or the
collector during this wave.

### Wave 4: resident and code-lifetime convergence

The process owner integrates directory, resident, route, queue, wake, and
owner-granted transfer. In parallel, the code-lifetime owner integrates the
ADR 0044 P3 and P4 authorities: one VM-local scheduler-shared text owner,
exact `CodeBinding`, and every publication entry point. Each deletes its old
authority before handing its schema to the native join.

### Wave 5: serial native join

One native-kernel owner joins the production word, roots, fragment and literal
leases, resident and `RunLease`, compiler facts, text, and binding into the
complete `gen_server` statepoint vertical. The nested call, tail call, and
same-process re-entry proof close semantic frame ownership before any physical
engine or call-convention tournament resumes.

### Wave 6: deletion, integrated evidence, and baseline

Owners close their matrix rows, delete superseded bridges, and update durable
documentation. The integrator runs one final fresh-eyes bridge audit, one full
preflight, and then the quiet-host baseline. The baseline reorders the
performance frontier and opens the continuation plan.

## Exclusive kernel ownership

The agent pool is parallel around a kernel, never inside competing edits to the
same authority.

| Kernel | Exclusive production owner | Work that may proceed in parallel |
| --- | --- | --- |
| Term encoding, heap, collector, roots | Term-kernel owner | Process frontier inventory, native compiler facts, code-lifetime backend proof |
| Fragment representation and detached conversion | Same term-kernel owner during V2 and V3 | Public API compile fixtures and subsystem boundary inventories after interface freeze |
| PID directory, resident, route, queue, wake, migration | Process-kernel owner | Term vertical and code-lifetime work after shared schemas freeze |
| Text artifacts, binding table, publication transaction | Code-lifetime owner | Resident work and data-only compiler facts |
| Compiler execution IR, statepoint descriptor, private emitter | Native-kernel owner, with emitter edits reserved for Wave 5 | Interpreter-oracle fixtures, OTP oracle generation, counter harnesses |
| Cross-kernel schemas and ADRs | Integrating maintainer | Read-only review and evidence packet preparation |

The integrating maintainer owns OTP adjudication, schema changes, retain or
revert decisions, merge order, final bridge deletion, and baseline acceptance.
Only one lane edits a representation kernel, process store, migration core,
code publication core, or compiler emission core at a time.

Erly changes are permitted when the selected reusable API is cleaner there,
but extraction is not a prerequisite for core convergence. A DREAM-local
surface should prove itself in production before moving to erly unless erly is
already the sole authority for that type or protocol.

## Exact checkpoint gate

Core structural convergence passes only when all statements below are true at
the same revision:

1. Every running and stopped VM term location holds the same `Copy`, no-drop
   private execution word. Remaining family owners are reachable only through
   exact heap or manifest descriptors. Public Rust still has safe natural
   owned and borrowed terms.
2. Lists and tuples have completed V1, V2, and V3. The new heap and canonical
   Fragment authority are the defaults, attached-fragment retention is the
   initial placement policy, the complete Fragment lifecycle and manifest law
   pass, the replacement unsafe backend has fresh evidence, and the old list,
   tuple, slab, ledger, and generic `OffHeapTerm` paths are gone.
3. One PID directory, stable arrival authority, boxed resident, queue
   membership, `RunLease`, wake protocol, and owner-granted transfer handle
   every production child request, substrate query, ingress, control, close,
   offline, and migration frontier. Lease minting consumes queue membership,
   pinned final-thread attachments terminalize before owner loss, and duplicate
   owners, unrestricted child factories, raw query routing, and thief-selected
   transfer are gone.
4. One VM-local text owner serves all schedulers. Its `TextArtifact` owns a
   real independently reclaimable text map and optional material map by value,
   plus an exact closed-graph ledger. Platform unwind registration is either
   typed `NotRegisteredForProduct` for the selected product or owned and
   deregistered before unmap. Real `TextArtifact` and
   `CodeBinding` leases cover every native publication, activation,
   statepoint, parent continuation, suspension, exit, reload, purge, tracing,
   late compile, and shutdown path. Raw-address lifetime and per-scheduler text
   ownership are gone.
5. The real `gen_server` vertical passes with arbitrary migrated terms, moving
   GC, exact roots, typed effects and exits, migration, takeover, Rust interop,
   one nested call, one tail call, and same-process re-entry through a
   process-owned parent continuation. The interpreter remains independent and
   pinned OTP agrees on BEAM-visible behavior.
6. Counter conservation, fault and concurrency tests, safe-versus-unsafe
   proofs, process-density packets, one-VM and two-VM isolation, documentation,
   bridge audit, and the integrated preflight all pass. The quiet-host baseline
   is recorded and the active performance frontier is updated.

If any statement is false, work remains in this plan. Passing the checkpoint
does not claim that a deferred term family, physical native engine, host-wide
text store, placement policy, or public AOT product is complete. It makes
those follow-on changes safe to pursue without preserving the discarded
structural ceilings.

## Stop and revision conditions

Stop or revise a candidate when it:

- adds a universal lookup or reference count to common term, process, or call
  paths;
- moves measured work into statepoints, spills, helpers, fragments,
  compilation, context delivery, or retained memory;
- materially reduces lightweight-process density;
- cannot preserve natural safe Rust ownership and borrowing;
- creates a permanent dual representation or general compatibility layer;
- taxes the common one-VM case solely for a many-VM stress case;
- depends on an unmodeled GC, ingress, wake, migration, re-entry, publication,
  or purge race; or
- loses its named downstream consumer.

Revise rather than automatically reject a neutral candidate that establishes a
simpler, safer, or necessary architecture seam. Record that value directly and
do not fabricate a performance result.
