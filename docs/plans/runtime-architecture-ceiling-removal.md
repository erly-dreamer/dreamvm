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

File 02 owns only the remaining C1 default-authority switch, deletion, and
validation closeout on the production C3 resident base. Later C3 movement,
file 03 process-home work, C2 policy, and C4 through C6 remain parts of this
broader architecture program, but they do not block file 02. The
[current plan](../process/plan.md) owns that active scope and priority.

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
proof precursor is never mistaken for a live consumer. ADR 0048 governs every
direct replacement, and ADR 0051 prioritizes a conforming safe production cut
over reversible policy. Inactive precursors may land first, but each named
authority cuts over directly and leaves no shadow runtime, selector, or
compatibility backend. Comparison and rollback use repository history.
Branch checkpoints may preserve incomplete or known-red progress on the active
work branch. They are not accepted authority boundaries. Atomicity and the
single-authority rule apply to the integrated candidate that opens the path,
not to every intermediate commit in its branch history.

| Boundary | Selected architecture | Current production status | Core closure |
| --- | --- | --- | --- |
| Execution term | One private 64-bit `ExecutionWord` that is `Copy`, has no drop glue, and never owns a graph. Running and stopped VM storage moves only this word. Public Rust uses natural `OwnedTerm` values and call-scoped borrowed handles. | Ordinary runtime defaults use the selected `ExecutionWord` in the ProcessHeap destination, resident mailbox roles, exception roles, yielding slab, and scheduler root inventory. The migration selector is deleted. Remaining boundary completion and integrated deletion acceptance remain open. | Make the private word authoritative in every X, Y, stack, root, heap, fragment, message, scheduler-bank, activation-spill, exit, and stopped-continuation slot. |
| Term ownership | One coallocated B5 `RegionSetOwner` inside each `ProcessHeap`, plus literal owners, Fragments, and exact external manifests, owns storage. The owner has fixed direct spaces, lazy cold slots, and owner descriptors. A deferred family may use a family-specific owner-level descriptor, but its owner never enters execution-word storage. Slice 5b is heap-only; Fragment attachment is a later optional 5c schema opening. | Ordinary defaults use `ProcessAdmission` carrying Process plus ProcessHeap, and the heap embeds B5. Exact Fragment, `OwnedTerm`, cohort, and direct-build coordinators are real consumers. Complete all-holder and deletion acceptance remains open, and no attachment capability is selected. | Complete one atomic Slice 5b cut across every running, stopped, public, detached, literal, metadata, and durable subsystem holder. Delete generic `OffHeapTerm` and owning-`Term` conversion authority while using heap-copy-only ingress. Zero-copy attachment remains closed until a continuation packet proves and opens 5c atomically. |
| Heap and roots | One compacting generational process heap contract, one typed `RootInventory`, and one safe production backend share identical words, roots, manifests, and behavior. A feature-gated unsafe algorithm may compete later without changing those authorities. | Ordinary defaults use the scheduler's selected `RootInventory` to count and visit opaque `ExecutionWord` holders through the ProcessHeap coordinators. Complete holder, collection, density, and deletion acceptance remains open. | Replace the old cons slab and stable-box ledger, prove minor, major, and full movement with the safe backend, pass the hard density gate, and delete the incompatible old arena. Unsafe backend and default-policy work belongs to continuation. |
| Detached ownership | One canonical exact `Fragment` authority owns a self-contained graph, root offsets, typed external leases, and its exact external manifest. Heap copy is mandatory in 5b; attachment retention may open only after the independent 5c proof. Public owned Rust terms are explicit boundary values, not VM carriers. | Ordinary consumers install Fragment, `OwnedTerm`, and one-backing cohorts into ProcessHeap. Generic `OffHeapTerm` is deleted. Remaining complete-graph terminal joins and integrated deletion acceptance are open. | Slice 5b replaces every reachable generic detached boundary and proves exact build, seal, transfer, copy, retirement, and manifest release. Continuation may optimize sharing, integration, adoption, chunking, and placement over that closed authority, but cannot retain a generic owner or conversion seam. |
| Process authority | ADR 0043 selects one joined generation-stamped admission transaction, stable `ArrivalCell`, one-mutex `ArrivalIngress` cohort, scheduler-local indexed arena of boxed residents, whole-store-borrowing non-cloneable `RunLease`, per-sender-target ordering, and consuming owner-granted transfer. ADR 0045 selects one logical execution matrix with lazy out-of-line BEAM state. ADRs 0048 and 0051 require direct, production-first authority cuts. | The selected PID lifecycle, lazy `ArrivalIngress`, N=1 owner-local batch, typed notice transport, scheduler-local `ResidentStore`, stable slot arena, boxed resident body, exhaustive membership, scoped `ResidentOps`, and whole-store-borrowing `RunLease` are production. The selected producer and delivery-wake authorities are deleted. Fixed residency remains; movement and consuming transfer are open. | Later, outside file 02, add consuming owner-granted movement over the existing ingress and lease authorities. Preserve full generation validation, real mailbox fold and OTP signal behavior, growth density, wake and park, transfer, and terminal close. |
| Rust and BEAM process execution | ADR 0045 selects process-owned MFA and fun apply as an active-mode transition of one pid, resident, mailbox, lifecycle, and process-local state owner. Process call and explicit isolated eval remain distinct. | Native MFA and fun apply still create transient helper processes. Async and thread homes still remove mailbox terms through `TaskBridge`. The selected endpoint has no production adoption. | Later, outside file 02, publish and resume one native parent around interpreted or generated child execution, preserve exact roots, scheduling, cancellation, and code lifetime, then directly switch each complete process home and delete its helper and second-mailbox authority. |
| Native statepoints | A scheduler-local running bank and compact process-owned spill use descriptor-verified explicit publication. Typed exits, effect phases, exact roots, reductions, exceptions, interrupts, and continuations reconstruct one process without replay. AOT and JIT consume one schema. Entry consumes production `RunLease`; yield or suspension returns it before publication, and resume consumes a fresh lease. | A shared static schema and verifier precursor exist. C3 production `RunLease` is implemented, but no generated path consumes a runtime admission certificate and C1 keeps generated execution disabled. | Later, outside file 02, close the minimum execution-word-safe local-region product, verifier, roots, reductions, `RunLease`, yield, resume, and typed exits required by ADR 0050. Then complete the broader real `gen_server` vertical. |
| Native code lifetime | ADR 0050 selects one `NativeCodeService` per VM as the sole bounded P3 artifact-store and P4 binding-directory authority. The code server retains generation lifecycle and each exact module/literal owner, while activations and continuations own binding leases. P3 and P4 proof work may precede C1 and C3 while unreachable. Production follows both cutovers and the initial C5 packet; later AOT enters through the same service. | ADRs 0042 and 0044 close the product, ownership, and binding contract. P1, P2, and the bounded P3 store are inactive and production-unreachable. One opaque owner is rooted per exact VM, with separate stores and accounting across VMs. The code-server generation-record and seal half of P4 is implemented and unreachable from native code. The P4 binding directory remains absent. Generated execution is disabled. Static artifact classification rejects the historical owning product before entry resolution; passive metadata inspection remains available. | Slice 5b creates an interpreter-only era with a rejection-only legacy tag. Later C4 and C5 work may close P4 and open the exact default-off scheduled local-call surface; it does not block file 02. |
| Evidence | Structural counters are the loaded-host feedback loop. Real fixtures, the independent interpreter, pinned OTP, Loom, fault injection, and density packets close correctness and representation gates. | The selected lower term, ProcessHeap, root, resident, and RunLease authorities now compose. File 02 still needs integrated C1 holder and default-collector evidence; later statepoint, literal-activation, and binding evidence belongs to its own work. | Use targeted affected checks while checkpointing branch progress. Batch `just gate` and workspace nextest when checkpoints compose an integrated candidate, then run one final preflight before acceptance. Continuation begins by recording the first new quiet-host baseline. |

The execution-word decision tightens the transitional contract described by
the term migration design. An unmigrated family may retain an old payload only
inside a `RegionSetOwner` or fragment-manifest descriptor. A copyable execution
word refers to that descriptor. The old owning value itself cannot be stored in
X, Y, a stack, a root, a message, a spill, or a stopped continuation.

## Non-negotiable core invariants

- Copying or dropping an `ExecutionWord` performs no retain, release, trace,
  allocation, or family dispatch.
- One typed root schema names every running, stopped, detached, literal, and
  native term-word location that can survive a moving collection.
- One `RegionSetOwner` inside `ProcessHeap` atomically replaces legacy heap
  owners. It is never an additive sidecar or scheduler, PID, or rare-state
  table. Ordinary direct projection performs zero attachment or VM-domain work.
- A process graph is owned by one process heap or one canonical `Fragment`
  authority with exact root offsets, external leases, and manifest. A public
  `OwnedTerm` is converted deliberately at the Rust boundary and never becomes
  a generic VM detachment mechanism.
- One PID entry owns lifecycle and ingress. One resident owns mutable process
  state. One `RunLease` authorizes execution. Route identity never substitutes
  for any of those authorities.
- Work becomes runnable only after every causally prior ingress, wake, timer,
  port, native-completion, distribution, source-control, and migration
  frontier is reconciled to the exact resident generation.
- The VM-local `NativeCodeService` owns each exact `CodeBinding` entry. Every
  native activation and suspended or process-owned parent continuation owns
  the exact `CodeBindingLease` and term-storage leases needed by its statepoint,
  exit, suspension, or resume. A raw address or counter snapshot is never a
  lifetime authority.
- The interpreter remains an independent semantic oracle. AOT and JIT may
  share compiler execution IR and statepoint schemas, but generated metadata
  cannot certify itself.
- One-VM work pays no fleet-wide lookup, lock, reference count, or text-cache
  coordination tax. Process density cannot be traded away for local
  throughput.
- Each production authority switches once under ADR 0048. A semantic
  interpreter tier or algorithm over the same representation may remain, but
  a shadow owner, runtime selector, or compatibility backend may not.
- A migrated or durable boundary accepts every valid BEAM graph. Descriptor
  coverage, complete root and interior rewriting, DAG sharing, map and HAMT
  semantics are cutover prerequisites, not follow-up compatibility work. The
  five binary-vheap policy words now settle atomically inside ProcessHeap.
- Slice 5b converts the complete reachable durable-holder inventory, including
  public and host boundaries, spawn, distribution, ETF, timers, scheduler I/O,
  ETS, persistent terms, ports, sockets, native inboxes, resources,
  configuration, tracing, registries, literals, metadata, debugger, and loader
  state. Later policy work cannot retain generic `OffHeapTerm` or owning-`Term`
  conversion authority.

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
  ADR 0042 owns closed-product equality, the key-v2/manifest-v1 split,
  code-server generation seal, and late service binding-open contract. The
  current statepoint schema remains rejection-only. ADR 0050 sequences a later
  post-C1, post-C3 product selection and deliberately names no placeholder
  fingerprint, ABI number, product name, or product identity. The product is
  default-off unless its own evidence-backed ADR explicitly decides otherwise.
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
  selects pending-spawn admission, stable arrival, the exhaustive taskless,
  lazy BEAM-task, Rust-host, and fiber resident matrix, typed host child
  admission, exhaustive substrate-query authority,
  `ProcessServices`, queue-consuming `RunLease`, per-sender-target ordering,
  wake, park, close, consuming quiescence, owner-granted transfer, and pinned
  final-thread terminalization. The safe physical follow-up selects one
  scheduler-local stable slot-id arena, boxed resident body, whole-store
  borrowing `RunLease`, and `RecoveryPending` unwind restoration. Directory,
  growth and further optimization layouts retain their stated open gates. The
  safe ArrivalIngress packet separately selects a route mutex plus one lazy
  ingress-state mutex for accepted and observed frontiers and wake authority
  while leaving production adoption open. Apply ADR 0009 afresh to resident
  transfer and the generated ABI before production adoption; the selected safe
  arena and ingress cohort add no unsafe review.

### C1: make the word, heap, roots, and first families authoritative

RegionSet convergence uses these review boundaries:

- [x] Slice 1, `Contracts and layout proof`, freezes process-owned replacement,
  the three nonwrapping 5b clocks, compact tuple and cons arithmetic,
  root-group and publication semantics, current default and
  `unsafe-arena` layouts, and lazy, 48-byte inline, and 64-byte inline
  replacement arithmetic. It changes no production path and mints no
  attachment capability. The reproducible packet is
  [term RegionSet contract and layout proof](../perf/experiments/term-region-set-layout.md).
- [x] Slice 2, `Fragment backing and root identity`, implements
  `FragmentBackingV1`, a retained O(1) exact-start and shape index in
  `SealedFragmentSegment`, and opaque `RootId` values within one move-only
  `RootGroup`. It mints no attachment capability. Structural seal normalizes
  dense one-based segment IDs, retains a two-bit start-kind index, and returns
  its 592-byte report outside the proof and lifecycle. The lifecycle consumes
  the proof into full checked `SegmentId` plus `WordOffset` backing without
  copying or swizzling payload words. The 512-segment, `2^24`-word stride was
  only a fallible view for the deleted attachment proof, never Fragment
  correctness identity. The lifecycle mints the complete nonempty group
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
  publication-guard proof. That guard was 5c candidate evidence and is now
  deleted. Closing nonblockingly seals new admission. In 5b each
  scheduler drains `ProcessHeap`, embedded `RegionSetOwner`, and local term
  stores before releasing its lease. If 5c selects a publication guard, that
  guard borrows and drains under the same lease. The final lease terminalizes
  the term domain exactly once before identity terminalization.
  `TermDomainState` never owns, discovers, or projects a process RegionSet.
  This slice mints no attachment capability.
- [x] Slice 4, `Term-only guarded append-only attachment, projection, and read
  scan`, is complete as historical evidence and now deleted. It joined one
  private move-only owner, its publication marker, two stable prototype direct
  spaces, and a lazy cold directory, and proved a guarded append-only
  attachment transaction, a borrowed projection, and an allocation-free
  immediate tuple-and-cons scan. It never embedded in `ProcessHeap` and never
  supplied a 5b slot, clock, guard, or reference. ADR 0049 selects coallocated
  B5 instead, Slice 5b is heap-only with no dormant attachment arm, and 5c
  remains closed until a continuation packet reopens it from fresh
  current-main evidence. The source is removed under the same doctrine that
  deleted rejected B4; repository history retains the measurements, which the
  [RegionSet layout packet](../perf/experiments/term-region-set-layout.md) and
  the
  [placement-candidate packet](../perf/experiments/term-region-set-placement-candidates.md)
  also record. At this historical packet boundary, physical `ProcessHeap`
  embedding remained in the atomic 5b replacement, with no optional or
  parallel sidecar. The selected B5
  implementation must keep exactly one thin eight-byte inline handle, request
  at most 40 out-of-line bytes subject to a fresh current-main empty-process
  density comparison, allocate no empty direct or cold backing, use at most one
  placement allocation, bound direct and cold depth at two and three, and
  perform zero direct-path `Arc` operations. The independent resident-mailbox
  layout packet is complete historical evidence and selects no current schema
  or owner placement.
- [x] ADR 0049 adjudicates the completed storage comparison and selects B5.
  Repository history retains the comparison; the rejected implementation,
  feature, selector, reports, sessions, and tournament-only tests are deleted.
- [x] ADR 0049 selects B5 as the sole physical owner: one eight-byte
  `ProcessHeap` handle to one 32-byte-header coallocation on the explicit
  64-bit target contract. Production unsafe is confined to
  `execution_word/region_set/storage.rs`; no candidate discriminant, feature,
  safe physical peer, selector, shadow owner, or separate B4 core is admitted.
  The rejected source and evidence surfaces are deleted.
- [x] Slice 5a packet one implements the representation-neutral category seal:
  one exact allocation, category-major ranges, one mutable enumeration,
  aggregate inbox front and back placement, and retained typed zero proofs.
  At this packet boundary, production holders remained `Term` and the legacy
  adapter consumed the verified allocation without copying its slot list.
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
  At this packet boundary, holders and `LegacyRootsetAdapter` remained `Term`,
  so this packet pulled
  neither 5b heap replacement nor 5c attachment trace and reuse authority
  forward.
- [x] Implement the private selected B5 fresh-owner precursor in
  `execution_word/region_set/storage.rs`: fallible checked layout, exact
  initialized-prefix cleanup, one coallocation, provenance-derived direct and
  qualified cold-record projection, retained deallocation layout,
  prepublication rollback, three-clock rejection, and exactly-once close,
  exhaustion, and drop terminals. At this precursor boundary it remained
  unreachable from `ProcessHeap` and granted no production constructor.
- [x] Extend the private B5 precursor through checked spare capacity,
  consuming stopped growth, and pre-swap rollback for tuple and cons direct
  objects plus resident flat-map and native-record children. The admitted
  packet validates every root and interior execution word, rewrites direct
  aliases and shared DAG edges from candidate provenance, preserves owner,
  scope, and descriptor generations, and publishes with one handle replacement
  only after complete validation. Every failure returns the original roots and
  leaves the source owner byte-for-byte authoritative. At this packet boundary
  it remained private and had no `ProcessHeap` consumer, attachment arm,
  public facade, B4 peer, quarantine, or leak terminal.
- [x] Expand the private B5 record and relocation table through exact typed
  big-int, float, ref, MagicRef, port, resource, pid, flat-map, and native-record
  descriptors. The private `0x87` resource record owns one exact `ResourceRef`
  Arc identity, contains hostile final Drop before and after publication, and
  never invokes explicit close during movement or retirement. It adds no
  Fragment carrier, 5c path, public term conversion, or production consumer.
  The private `0x84` MagicRef record and its private Fragment carrier preserve
  any constructible Internal or External `Ref` shell and its complete payload
  without invoking the optional save or recovery hook. The Fragment copy joins
  each exact locus into one fresh cold descriptor. Central `MagicPayload`
  retirement contains a hostile final opaque-program destructor without a
  second B5 or Fragment incident channel. The locator codes match
  `owner-descriptor-v1`;
  identity values retain their exact leases, and resident containers expose
  every child. The table exhaustively classifies `MigrationTermFamily::ALL`;
  dormant Fun and topology-neutral raw-HAMT pair carriers now have exact
  resident descriptors. Checked nonrecursive relocation preserves mixed
  cycles, DAG aliases, source authority, original roots, and exact record-drop
  prefixes.
  This closes only the expanded typed subset, not the production holder or
  unrestricted family cut.
- [x] Add the ordinary-binary B5 prerequisite and the reusable binary-vheap
  transition kernel. B5 now separates one owner-local qualified `BinaryLease`
  identity from its shared `Arc<[u8]>` payload, admits inline and leased binary
  and bit-binary windows plus typed match contexts, scans each reachable lease
  slot once, and preserves the slot bijection across rollback-safe relocation.
  At this packet boundary, external native-resource storage still had a typed
  dependency rejection, which the following packet closes. The GC kernel now
  preserves VM-local heap-table rounding, spawn initialization, runtime
  floor-only updates, strict young and equality old pressure, minor promotion
  with a stable old limit, and full-sweep resizing from pre-sweep young
  overhead. This is a private prerequisite, not `ProcessHeap` usage or closure
  of the production five-word policy.
- [x] Replace the generic native resource-binary owner seam with the closed
  term-layer `NativeResourceAllocationManifest` and
  `NativeResourceBinaryLease`. One resources-layer allocation remains the
  lifecycle authority for its exact `Ref`, payload type, generation lease,
  monitors, finalizer, and selected zero-copy windows. Each selector mints a
  distinct owner-local binary lease; derived windows and repacks share that
  lease and its one allocation-manifest edge. The private B5 descriptor admits
  this native source, scans one reachable qualified lease once, and relocates
  it with unchanged-source rollback and exact final drop. Structural guards
  enforce the sole production implementation and construction paths. Exact
  layout and allocator tests preserve the 16-byte ordinary storage and 32-byte
  value records while recording the two cold requested allocations. This is
  still a private dependency packet, not `ProcessHeap` wiring, cross-owner
  transfer, or resource and magic-ref term-family admission.
- [x] Close the private B5 immutable binary-owner shell over Ordinary,
  NativeResource, Writable, and Repacked storage. Capture freezes Writable
  Untouched or Used pin charge independently of later owner-count changes;
  migration-only Repacked metadata preserves a Writable root and charge while
  remaining a derived, unforced-small form. Only exact whole small native or
  frozen-writable values may retain a lease through 512 bits. The consuming
  mint returns exact storage on typed rejection, and stopped relocation,
  collection, rollback, and retirement use the existing one-swap B5 path.
  Production and cross-owner Fragment destination factories, cross-owner
  match-context transfer, mutable alias-cohort pinning, `ProcessHeap`, and
  production consumers remain open.
- [x] Implement the closed admitted-universe `PersistentMapStore` prerequisite.
  One exact VM owns the shared private 16-way OTP-shaped HAMT kernel with a
  fixed DREAM-local semantic hash stream, independently retireable direct-root
  key and value cohorts, exact collision checks, atomic bulk construction,
  replacement, removal, and a fixed-depth owning cursor with no heap reserve.
  One borrowed-header and indexed-value semantic-source seam serves the
  production `PersistentRoot` adapter and test-only current-`Term` and
  independent adapters for small, canonical boxed-bignum, exact finite-float,
  atom, same-VM and manifest-joined ordinary External `Ref`/`Port`/`Pid`, joined
  local MagicRef identity, joined legacy Resource identity, Binary, BitBinary,
  nil, tuple, NativeRecord, dormant Fun, and cons semantics.
  Resource identity uses an opaque joined pointer-only projection with no new
  owner edge or close authority. Local MagicRef identity uses a copied
  numeric-only projection and retains its payload only through the existing
  Fragment manifest; the Store receives no `Ref` or payload and invokes no save
  or recovery. Binary semantics expose only significant chunks and length,
  independent of inline or leased representation, offset, and retained backing
  shape. Ordinary and MagicRef references normalize trailing zeros and
  compare high to
  low, ports compare by id, and pids compare serial then id; those numeric
  shells remain stable across distribution activation and terminalization.
  Ordinary External identities borrow their exact canonical node, creation,
  and numeric metadata from a same-locus Fragment-manifest owner. Records follow
  pinned OTP 29 module, name, export, arity, all-field-names,
  then all-values order; only values enter the iterative DAG walk. It rejects
  foreign-VM roots, non-i61 values exposed
  through a small arm, i61 values exposed through a boxed bignum arm, nonfinite
  floats, and a deferred record descendant before equality or publication.
  External MagicRef provenance rejects during complete semantic validation before
  hashing, comparison, or publication. The Resource and MagicRef Fragment
  sources remain test-only and inactive. Selected counters are a complete local
  production MagicRef holder vertical; generic Resource and the remaining
  MagicRef holder and root integrations remain open.
  A root-only consuming constructor admits an opaque direct same-VM Store as a
  nested map. One iterative operation-scoped engine discovers each immutable
  Store DAG, prepares each transient key schedule once, and supplies
  representation-independent map-rank routing, exact equality, and size without
  recursive whole-Store calls. Each immutable Store version owns one order
  lineage: Flat versions retain physical ordinals while HAMT versions derive
  current semantic order. It accounts and clears transient Store edges and reserves
  the complete two-key graph union before bulk semantic growth is disabled.
  One transitive census deduplicates Store, physical HAMT allocation, and
  Fragment identities while counting independent manifest leases separately.
  Final nested retirement drains one safe consuming HAMT worklist without
  recursive Store drop. The 64-bit `PersistentRoot` and direct-root entry
  layouts are 40 and 88 bytes. Structurally sealed Fragment flat-map and
  topology-neutral raw-HAMT pair carriers now use the same iterative map-rank
  engine at any admitted depth. An operation-scoped
  move-only Fragment edge binds one backing to one ownerless sorted schedule;
  bulk preparation retains only selected-key schedules across the no-growth
  latch. The production `HamtMapStorage` source-node adapter remains separate.
  Its VM-bound scope also materializes one caller-owned BEAM-key-ordered root
  sequence. Fallible buffer reserves and any dynamic semantic sort precede the
  single key and value clone per row; Flat lineage requires no sort. The Store
  retains no transient schedule or cache beyond its typed representation
  lineage. Retained 24-byte vector control, row payload and root edges,
  transient sort and semantic workspace, clone operations, and unavailable
  allocator, bucket, and RSS axes are reported separately. Pinned OTP behavior,
  properties, faults, strict-provenance Miri, layout, ownership, and truthful
  scratch observations cover the private precursor. The same borrowed-order
  authority implements one private scope-bound exact whole-Store comparator.
  It rejects foreign Stores before length observation, compares unequal sizes
  without allocation, compares all representation-owned keys before values,
  clones no roots or owners, and reports five transient vector capacities plus
  semantic work.
  This is DREAM's admitted-universe exact total order under the pinned OTP 29
  size, key, then value operator law, not a claim about OTP exact-mode
  `cmp_term/2`'s flat-map atom-index shortcut. Full-family production
  adapters, public or observable ordered iteration, the production
  `HamtMapStorage` adapter, production retained-map input, deterministic ETF, public hashes,
  cross-VM rebuilding, `ProcessHeap`, mailbox, and 5c consumers remain open.
- [x] Join `PersistentMapStore` to the private B5 owner with the exact detached
  `0x8b` `HamtDescriptor`. Its 16-byte record owns one store `Arc` plus one
  owner-local binary-lease generation, exposes no execution-word child,
  preserves repeated store aliases and generation across stopped relocation
  and collection, and drops candidate and source edges exactly once. Fresh
  build rejects malformed inventory, foreign-VM stores, and fallible Store
  lease-census failures before publication-marker clock advancement and before
  any raw B5 allocation attempt.
  Qualified projection checks owner generation, scope epoch, slot generation,
  record kind and locus, and VM provenance. Binary and BitBinary roots expose a
  bit-only semantic view. A neutral complete-manifest census includes retained
  binary siblings and uses per-lease word flooring. Traversal-bound validation
  checks that census without charging it; reachable tracing folds it once under
  the descriptor's Young or Old generation. Broad HAMT family admission,
  production adapters, `ProcessHeap`, mailbox, and 5c usage remain open.
- [x] Add the private stopped full-reachability B5 collection transaction over
  the already admitted physical universe. One bounded nonrecursive trace now
  drives binary-vheap observation and transient young, old, and descriptor
  survivor marks. Collection preserves section identities and capacities,
  compacts live prefixes, advances moved descriptor-slot generations, rewrites
  every admitted child and alias from candidate provenance, retraces the
  complete candidate, and performs one handle swap. Every failure returns the
  byte-identical source owner and roots; rollback clones and committed dead
  descriptor payloads retire exactly once. Properties cover DAGs, cycles, and
  islands, while strict-provenance Miri and fault matrices cover the lifecycle.
  This is private stopped evidence only. It adds no production holder,
  promotion, resizing, persistent mark, Fragment carrier, or family admission.
- [x] Make the concrete eight-byte B5 allocation owner the sole private
  `RegionSetOwner` for stopped collection and Slice 5a root admission. The
  empty higher-ranked scheduler callback now lends that actual owner, whose
  32-byte B5 header carries the exact publication marker. Shallow admission
  validates exact direct starts and qualified cold records against that
  allocation. Term-domain, allocation, and fixed-layout construction failures
  remain typed and occur before the callback. The older Slice-4 attachment
  carrier remains private historical 5c evidence and cannot enter B5
  admission, collection, or public construction. The selected B5 owner now
  enters `ProcessHeap` only through the heap's typed coordinators.
- [x] Certify that private B5 `RegionSetOwner` as `Send + !Sync` inside the
  sole ADR 0049-audited storage module. The owner moves one unique optional
  handle without relocating its allocation. Exhaustive compiler assertions
  cover the header, descriptor and control storage, direct words, cold slots,
  and every admitted concrete descriptor record. Raw handles, partial drafts,
  projections, mutation scopes, and root admissions remain thread-bound.
  Cross-thread relocation, collection, explicit close, unwind, final
  term-domain lease ordering, and retained binary, native-resource, and HAMT
  ownership tests prove exact retirement. At this packet boundary it added no
  `ProcessHeap` placement, production holder, resident flight, C3 consumer,
  representation selector, allocation, or aggregate unsafe implementation.
- [x] Give fun invocation its exact code-server-issued callable-generation
  execution lease. Private CodeServer records are keyed by nonwrapping server
  and generation identity. Local fun admission checks current logical
  ErlFunEntry identity first, including identical-byte reload, then old only
  when distinct current does not own it. External fun admission selects exact
  current. The bytecode, apply/2, higher-order, and interpreter-backed callback
  routes retain the lease through structural active, return, catch, and
  higher-order holders. `PurgePending` closes entry before CPC, hard purge
  claims `PurgeKilling`, and abnormal claimed teardown remains
  `PurgeRetiring` until admitted leases drain. Spawn(Fun),
  `HostOp::ApplyFunNative`, generated binding, and universal MFA leasing remain
  outside this cut. The native `BindingOpen` and `CodeBindingLease` half stays
  C4/C5 work, and the structural Fun carrier remains separate.
- [x] Admit the private dormant structural Fun carrier without joining runtime
  invocation authority. Local and external value metadata and ordered
  environments now seal in Fragment, participate in `PersistentMapStore`
  semantics, and copy into a value-only B5 descriptor whose scan, relocation,
  collection, rollback, retirement, layout, accounting, fault, property, and
  strict-provenance evidence are closed. No callable-generation lease, loaded
  code module owner, native binding, artifact, cache, or ambient lookup enters
  the carrier.
- [x] Join the counters production MagicRef vertical through selected
  `counters:new/2`, `get/2`, `add/3`, `sub/3`, `put/3`, and `info/1`. The B5
  `0x84` descriptor is projected only through a lexical borrowed payload view.
  Term-building results and exact exception decisions retain one zero-root
  once-terminal across inventory retry, while mutators install prepared `ok`
  before one atomic update. Real-BEAM OTP differentials cover the complete
  surface, error metadata, same-owner and cross-owner use, forced collection,
  retry without replay, and teardown of an unpublished MagicRef plan. A private
  per-VM weak recovery domain closes direct ETF live-identity and expired
  ordinary-reference behavior in both heap compositions, including the
  selected inbound codec recipe. The four ordinary lexical selected ETF BIFs
  now retain bounded encode and decode continuations across yields, retry, and
  moving collection. Scheduler destinations own atom and export admission,
  MagicRef recovery and save, and complete-root terminal settlement. A
  pinned-OTP real-BEAM differential covers both call shapes, options, errors,
  live cross-owner aliases, expired fallback, large interleaving, and forced
  major collection.
- [ ] Complete unrestricted valid-graph and DAG admission and production
  collector integration, production Fun and the remaining Resource holders,
  exhaustive root integration, and the full
  remaining map semantic adapters. NativeRecord's private semantic shell is
  complete and structurally sealed Fragment flat-map and raw-HAMT pair carriers
  are admitted, but the production `HamtMapStorage` adapter, production map
  holders, and the other deferred descendants still block valid-graph closure.
  Close the remaining binary family with cross-owner destination-lease
  minting, Fragment and message transfer, and alias-sensitive introspection.
  B5-to-`ProcessHeap` accounting already settles all five policy words as one
  value. The maintained
  112-byte `ProcessHeap`, 800-byte `Process`, and 64-byte heap-policy model are
  current layout baselines. Rerun allocator, 10K, and 100K density after valid
  graph closure and production owner work are complete.
- [x] Delete the rejected B4 source, feature, selector, reports, sessions, and
  all tournament-only scaffolding. Repository history retains its evidence;
  selected B5, Fragment, PersistentRoot, and safe placement proofs remain.
- [ ] Slice 5b atomically replaces `LegacyRootsetAdapter`, safe young and old
  vectors, old `HeapRegions`, parallel manifest storage, every reachable
  running, stopped, detached, public, literal, metadata, and durable holder,
  and the resident mailbox schema. It never retains the owner as an additive
  sidecar. Runtime and public installation use heap copy, and the mailbox value
  is exactly `Heap(ExecutionWord)` with no dormant attachment arm.
- [ ] In the same 5b switch, replace generic `OffHeapTerm` and owning-`Term`
  conversion across spawn, host requests and replies, public terms,
  distribution, ETF, timers, scheduler I/O and completion, ETS, persistent
  terms, ports, sockets, native inboxes, resources, configuration, tracing,
  registries, operands, literal pools, module and loader metadata, debugger
  state, code-server values, and every inventory-named durable boundary. Each
  location holds `ExecutionWord`, canonical Fragment, or an exact named owner
  with complete scanner and manifest.
- [x] Close the local Fragment shared-owner prerequisite: consume
  `SealedUnique` into `SharedImmutable` authority with ordinary safe `Arc`
  ownership. Publish only complete batches that pair the exact owner with every
  `RootId`,
  roll back partial root preparation without changing the borrowed owner, and
  let only the final shared capability retire the backing, root group, empty
  manifest, and registration. Keep transfer, attachment, mutation, storage
  projection, production holders, and public SDK authority closed.
- [x] Close the persistent-root retirement-cohort prerequisite. Admit only
  canonical i61, atom, and nil immediates. Consume one complete shared Fragment
  root group, validate every capability against one exact backing, select one
  semantic root, and collapse publication to one owner plus `RootId` while the
  backing retains the complete group. Clone that unpartitioned cohort across
  future store versions, with the exact 24-byte immediate and 32-byte root
  layouts at that precursor boundary, later superseded by the direct nested
  Store root. Transactional fault, property, Miri, and UI evidence apply. Do
  not add HAMT
  nodes, semantic equality or hash, cursors, descriptors, process holders, or
  global entry-placement rules in this packet.
- [x] Extend the canonical Fragment carrier and existing lifecycle to finite
  floats and canonical signed-magnitude bignums. Keep the boxed header as the
  sole family discriminator after the retained start index admits Boxed,
  preserve exact signed-zero bits, and reject nonfinite floats, invalid signs,
  zero or high-zero limbs, and bignums in the i61 range before seal. Root and
  shared-owner correctness uses full `SegmentId` plus `WordOffset`; the compact
  5c coordinate is fallible only at the attachment transition. Preserve one
  backing, root group, manifest, and final retirement terminal.
- [x] Admit selected finite-float and canonical-bignum Fragment roots and
  descendants through the private `PersistentRoot` semantic adapter. Reuse the
  exact Fragment cohort and revalidate finite bits plus canonical sign,
  little-endian `u64` limbs, high limb, and i61 exclusion before equality or
  routing. Preserve signed-zero and integer-versus-float distinctions, collapse
  independently rebuilt bignums under last-wins insertion, and keep the view
  allocation-free across Fragment and `NumBigInt` sources. Keep ordering,
  public hashes, current-`Term` and scoped-execution production adapters,
  nested maps, cross-VM rebuilding, B5 holders, `ProcessHeap`, mailbox, public
  API, and all other family admission open.
- [ ] Close the canonical Fragment correctness lifecycle needed by those
  boundaries. Extend the proven local shared terminal to every remaining
  admitted family, then complete fallible build, seal, unique transfer,
  heap-copy installation, cancellation, external-manifest release, and
  retirement for every durable holder. Later policy work may optimize this
  lifecycle but cannot complete a missing holder or conversion.
- [ ] In the same 5b switch, delete production `legacy-owning-term-abi`
  authority and disable every generated route. `LegacyOwningAbi12` may remain
  only as a stale-artifact rejection tag until ADR 0050's post-C1, post-C3
  native switch deletes it. The interpreter handles every route in the
  interval. A replacement product is initially default-off and inherits no
  ADR 0024 evidence.
- [x] Keep the core Slice 5b mailbox heap-only. Optional zero-copy attachment
  moves to the continuation plan and remains closed until one later 5c packet
  atomically supplies its trace, quiescence, receiver-exit cleanup, retirement,
  reuse, layout, and density proof. Historical attachment evidence selects no
  core schema.
- [x] Mark and ledger the already-existing sole allowed HRTB root shim as
  `term/compatibility-root-scan`: `CompatibilityRootScanGrant` and
  `RootScope::with_compatibility_root_scan`. Delete it when production
  `RunLease` is the sole `RegionRootAdmission` mint and
  `LegacyRootsetAdapter`, the compatibility grant and method, and the owning
  `Term` root visitor have zero non-test references. No second root shim may
  enter the train.

- [ ] Replace running and stopped `Term` storage with the private
  `ExecutionWord` across interpreter X and Y banks, stacks, process roots,
  scheduler banks, compact spills, exit records, messages, and continuations.
  No such container may have term-family drop glue.
- [ ] Complete `RegionSetOwner` lifetime ownership across every process block
  and durable holder. The selected `ProcessHeap` already embeds B5 and its
  typed coordinators consume complete root inventories. Keep literal owners,
  Fragments, and exact external manifests as their named storage authorities.
  Give each remaining family an explicit owner-level descriptor and scanner;
  reject any container that can hide a process pointer from rewriting.
- [ ] Complete V1 for interpreter lists and tuples across constructors,
  projection, comparison, hash, format, ETF, minor and major relocation, and
  every literal, public call, process message, scheduler, thread, VM, and other
  carrier those families reach. No reachable carrier may fall back to
  `OffHeapTerm` or owning `Term`.
- [ ] Implement the minimum unique Fragment build, seal, transfer, and heap-copy
  installation path in slice 5b. Keep runtime and public attachment closed
  unless slice 5c selects it after complete tracing, quiescence, receiver-exit,
  retirement, reuse, and density proof. Convert process messages, every
  term-bearing signal and cross-scheduler record, staging and reply cells, and
  every remaining durable category named above exhaustively to the move-only
  canonical Fragment protocol. The Slice 5b resident mailbox value is exactly
  `Heap(ExecutionWord)`; 5c may later select and atomically introduce the
  heap-or-attached schema.
  The selected lower transaction copies the portable immediate, tuple, cons,
  finite-float, canonical-bignum, VM-local `Ref`/`Port`/`Pid`,
  self-describing NativeRecord, structurally sealed flat-map, and validated
  Binary/BitBinary, Resource, and MagicRef cohort into a complete replacement
  B5 allocation. Inline binaries
  stay direct; each
  distinct joined leased locus gets one fresh B5 support slot. It preserves
  full-locus aliases and rewrites the caller-supplied root cohorts. Each joined
  Resource locus receives one fresh cold `0x87` descriptor and qualified
  `INITIAL` slot. Pointer-equal distinct loci retain distinct Arc edges, and
  rollback never invokes explicit close. It retains its source through every
  transaction terminal. Each joined MagicRef locus receives one fresh cold
  `0x84` descriptor and qualified `INITIAL` slot without invoking save or
  recovery.
  NativeRecord needs no definition lease in this transaction. Its private
  `PersistentRoot` semantic kernel is now closed for exact metadata ordering
  and recursively admitted values, while a deferred descendant rejects the
  candidate. This prerequisite does not close arbitrary families, external
  manifest families beyond the closed Binary, Resource, and MagicRef carrier,
  every production holder, or the exhaustive holder conversion required to
  check this item. Its real ProcessHeap consumers use the selected complete
  `RootInventory`; no caller may construct a partial inventory.

  The loader and IR now carry one portable module-term image with preserved
  source literal and zero-environment fun provenance. Destination activation
  and import into the module's exact VM owner are the current in-progress
  boundary. CodeServer publication, generation lifetime, and complete literal
  holder conversion remain open, so the portable image is not yet a completed
  runtime activation path.

  The selected module-literal import currently copies the Fragment graph into
  the process RegionSet and retires its source. That copy loses the distinction
  OTP needs for `erts_debug:size_shared/1`: `copy.c` excludes live literal
  storage from the shared count, while `flat_size/1` counts its graph. Preserve
  an owner-qualified literal origin through collection and transfer, backed by
  a code-server generation lease. Before purge retires that generation, a
  scheduler transaction must materialize matching process roots, as OTP's
  `erts_copy_literals_gc` does. A permanent marker on the copied object would
  report the wrong size after purge. The selected heap also needs an OTP-shaped
  physical map-node account before either sizing BIF can report exact words;
  its current logical HAMT event stream does not establish C BEAM node layout.
- [ ] Account for descriptor registries and children; persistent HAMT nodes,
  roots, Fragment backings, caches, snapshots, and `Arc` operations; queued
  detached carriers; resume recipes; large nested HAMTs; and deep signal and
  mailbox backlogs. The resident-mailbox subpacket is historical 5c evidence,
  not a core layout. Complete current-main accounting for the heap-only 5b
  owner and every active durable holder remains a cutover gate.
- [ ] Convert trap, native, and fiber completion to canonical Fragments or
  consuming resume recipes and mailbox await to one process-owned move-only
  recipe. Public `OwnedTerm` may appear only after explicit egress, not as a
  durable VM carrier. Prove every match,
  timeout, interruption, cancellation, process-exit, install-failure, builder
  rollback, completion, and drop terminal exactly once. Zero process-word roots
  do not imply zero detached ownership. The selected direct ProcessBIF
  sub-boundary is complete: one thread-bound zero-root holder retains its exact
  `CallExt`, tail `CallExtOnly`, or `nif_start` continuation and executable
  generation beside the `Send` future, then consumes both across return, raise,
  recipe failure, refusal, cancellation, kill, close, containment, and teardown
  without redispatch or recharge. The selected `prim_file:list_dir/1`
  sub-boundary is also complete: its process-owned continuation projects the
  path before trapping, and one rootless retry request atomically settles the
  current-authority warning batch with the return without worker replay.
  The selected `dreamvm_native:get_state/1,2` sub-boundary owns one move-only
  mailbox recipe and settles message, timeout, interruption, cancellation,
  process exit, GC, and destination retry without request replay. Selected
  BEAM `Send` and `erlang:send/2,3` likewise detach the exact authored target,
  payload, return, ordinary-trace, and sequential-trace roles once across the
  complete current destination family. Default `list_dir/1` still stages
  owning warning terms separately; default mailbox await retains its raw
  callback and owning result, and default send retains its legacy staging.
  Remaining generic native, fiber, mailbox, and default-profile holders keep
  this aggregate item open.
- [ ] Make one safe backend with the identical word and public contract the
  production collector, and delete every incompatible old list, tuple, slab,
  ledger, and arena implementation in the same migration series. A later
  feature-gated unsafe peer and default decision require fresh continuation
  evidence and cannot delay this safe cutover.

### C2: hand post-correctness policy to continuation

Slice 5b ends core term work with every durable boundary using
`ExecutionWord`, canonical Fragment, or an exact named owner; a complete safe
collector; heap-copy-only mailbox ingress; and natural public `OwnedTerm`
egress. Sender observation, selective-receive ordering, escaped roots, exact
root offsets, manifest release, and deletion of incompatible legacy owners
remain C1 correctness requirements.

Fragment sharing and integration, chunking, segment adoption, optional 5c
attachment, heap policy, unsafe collector competition, and a later default
decision are reversible policy. The
[runtime architecture continuation plan](runtime-architecture-continuation.md)
owns them after the structural checkpoint. They cannot retain or recreate
generic `OffHeapTerm`, owning-`Term` conversion, mutable shared fragments, or
an unconverted holder.

### C3: integrate one resident, ingress, wake, and transfer authority

[ADR 0043](../decisions/0043-join-pid-admission-resident-and-transfer-authority.md)
closes this section's logical contract. The process-layer directory lifecycle
is now production. One `PidDirectory` reserves `+P`, mints a nonwrapping PID and
directory generation, installs a private `ArrivalCell`, and carries that
move-only reservation through process-table or scheduler-wired host
installation. Liveness and routes are projections of that cell. Pre-wiring
route fill is exact-generation and one-shot, pending-spawn activation publishes
exact-generation `Active` before its owner-local queue token, and file-device
PID replies wait for scheduler publication. The inactive movement precursor
retains the same generation but grants no production transfer authority.

The stable cell now implements `Reserved`, `PendingSpawn`, `Active`, `Moving`,
`Closing`, and `Dead`. Its selected ingress is installed at most once. One
coherent route resolution pins the cell and carries the exact PID, directory
generation, nonwrapping route epoch, and routed state. Selected publication
lazily opens and clones the cell-owned `Arc<ArrivalIngress>` into its notice or
resident claim.
The visible fields grant no authority and every movement operation revalidates
the cell. The movement precursor is process-private and has no resident-owner
grant. It preserves the exact `PendingSpawn` or `Active` source phase across
destination publication, source restoration, and abandonment; abandonment
cannot publish `Dead` or release `+P`. One total packed-state decoder rejects
reserved encodings and invalid field combinations without panicking. Reaching
the final route epoch closes ingress admission and enters an unclaimed
fail-closed `Closing` with the honest source phase rather than wrapping.

Every terminal transition uses one two-phase close protocol. Under the exact
PID shard and cell locks, the directory claims or publishes `Closing` and
snapshots the once-installed ingress. It then releases every PID lock before
sealing admission. Reacquisition must revalidate the same cell, generation,
source phase, and close claim before cleanup or terminal publication can
proceed. Posted notices and resident claims separately drain or purpose-retire
accepted entries outside those locks. This prevents an admitted NIF send whose
trace re-enters the same PID shard from forming a lock cycle, while concurrent
close and exhaustion remain one-shot and fail closed.

Closing removes liveness and routing and permits one exact cleanup owner. Only
resident cleanup publishes `Dead`. Exit, halt, and table teardown close
ingress admission, remove the resident, contain arbitrary process-owned
destructor unwind while the generation remains `Closing` and `+P` remains
charged, then finish the exact close and resume any captured panic. `Dead`
replaces the map's strong cell with a generation-matched weak tombstone,
releases `+P` exactly once, and only then allows the cleanup pin to drop.
Earlier route pins can retain the dead cell and ingress without consuming
process admission. Same-key reuse waits until the last pin removes that exact
tombstone, then receives a newer directory generation. Zero-pin close and
VM-owner-first drop are explicit regressions.
The inactive resident-flight design owns the same transaction explicitly.
Its proposed abandonment and every pre-seat failure close admission before
dropping the process, keep `Closing` and `+P` until that destructor finishes,
then publish `Dead` and release admission exactly once. Its destination design
completes all fallible preparation first and transfers the process plus exact
reservation in one allocation-free seat, so reverse local-drop order cannot
terminalize a resident that still exists. Production does not construct this
flight.
The current 64-bit Linux cell is 72 bytes with 8-byte alignment and its
live-or-dead map value is 16 bytes with 8-byte alignment, excluding the `Arc`
control block, allocation, key, bucket, and hash-map control bytes. The selected
complete inactive proof cell remains 128 bytes and the 10K/100K density packet
stays open.

Feature-gated lifecycle counters join reservation, publication, close, dead,
reclamation, lookup pins, exhaustion, physical buckets, and `+P` in one
stopped-worker conservation query. The inactive movement proof's counters bind
each successful begin to one exact destination activation, source restoration,
or abandonment. Abandonment records source restoration, an already-settled
race, or inconclusive corruption. Sticky saturation makes dependent
conservation inconclusive rather than silently wrapping. Production exposes no
movement counter or writer. Observational snapshots grant no authority.

Production staged delivery checks physical residency first. A miss performs
one coherent resolution, stages only through its producer, and posts one typed
wake retaining the same observation. Receivers re-resolve, restamp superseded
routes before action, and fail closed on terminal relations. The raw lane
remains for coordination and external-completion wakes. Split-record movement
is deleted: a resident remains on its admission home, every physical owner
drives its complete local event loop regardless of the reported online count,
and `MigrationOverride` records only static non-base placement.
Resident flight, the final arrival and wake frontier, and consuming
owner-granted transfer remain later packets. Boxed residents, exhaustive queue
membership, and whole-store-borrowing run leases are production.

The [physical resident decision](../perf/runs/resident-store-run-lease-choice-2026-08-11.md)
is closed and production `dreamvm-sched` owns one
`HashMap<ResidentKey, SlotId>` and one stable slot-id arena. `ResidentKey(u64)`
is a private packed `(id, serial)` coordinate derived only after the store's
`VmIdentityDomain` validates the complete pid. It is not the public cached
`dreamvm-process::LocalPidKey` and grants no lifecycle, flight, or exported
numeric authority; every directory, route, resident, slot, lease, and
attachment generation remains an independent typed check. Each slot joins a
generation, one
`Option<Box<ResidentBody>>`, intrusive queue links, and an exhaustive parked,
queued, leased, closing, vacant, or `RecoveryPending` membership. One
non-cloneable, `!Send` `RunLease` owns the extracted box and borrows the entire
store. Fallible validation and allocation occur while armed; an infallible
tail consumes a normal disposition, while armed `Drop` restores the exact slot
allocation-free as `RecoveryPending` without queue publication.

The production switch keeps concrete `ResidentOps<'scope>` and its private
semantic operation table in `dreamvm-process`. A safe, doc-hidden higher-ranked
callback constructor lets `dreamvm-sched` populate stack-borrowed callbacks
from `&mut RunLease` and run a fresh-scope continuation with
`&mut ResidentOps`. No facade or lease-derived reference escapes, and the
mechanism adds no public
backend trait, selector, unsafe erased pointer, or per-call allocation. The
scheduler-facing `DriveRustProcess::drive` contract has already direct-cut to
concrete `&mut ResidentOps`; production populates that capability from the
current `RunLease`. File-device delivery and native-only and BEAM fiber
receive-any have also direct-cut to the same semantic native-message take, with
their lexical bind ending before deadline, wake, or park mutation. The
retained bare-table form is low-level composition only. Fast resume carries
membership and attachment-quiet facts into its lease-owned context, deletes
the raw queue and native-host projections, and retains at most a probe over
disjoint I/O and immutable environment facts.

Both startup shapes have direct-cut admission configuration through their L7
construction boundaries. Native-only uses one typed `ProcessKernel`
constructor. BEAM carries the checked process, pending-work, and
distributed-spawn cleanup policies through `SchedulerSeed` into scheduler
construction. The fresh PID directory, shared defaults snapshot, and empty
cleanup registry are configured before runtime-helper or `Node` publication.
Host runtime no longer borrows the table or calls post-construction policy
setters on either path. These boundaries survive the production
`ResidentStore` switch and add no selector, stored copy, or scheduler-loop
work.

Rust-host attachment authority has also direct-cut independently of resident
storage. One private scheduler-local `HostAttachmentStore` owns the opaque host
and the Rust-host half of the child activation gate from allocation-complete
preparation through PendingSpawn publication, activation, release or retry,
insertion-order drive, immediate or deferred close, and teardown. Its key joins
the store-validated PID coordinate to the exact directory generation and an
independent typed attachment generation while each entry retains the full PID.
Closing tombstones contain no host and ensure a deferred FIFO completion cannot
select the terminal twice. The remaining gate map is fiber-only. This removes
the bare host vector without adding another resident owner, runtime selector,
or per-process field; the production `ResidentStore` body retains the same
key.

Root Rust-host admission now uses one typed scheduler transaction rather than
the former raw spawn followed by a separate attachment install. It prepares
the candidate's off-heap policy, pending tracker, native initial call, exit
policy, and attachment capacity before publication, then joins resident
publication to Active attachment seating. Optional root gen_server registration
follows against the live candidate and exact-rolls back on collision before
init, task start, or PID escape. Failed start and init paths extract the exact
unstarted attachment, complete full scheduler teardown, and drop user state
last. This cut deletes the parallel production installer while retaining the
doc-hidden bare-table adapter only for low-level composition and tests.

The topology prototype did not prove production VM, PID, directory, route,
lifecycle, resident or attachment generations, active attachment extraction,
thread-home finalization, or ArrivalIngress. The production cuts now own those
fixed-residency boundaries. Selected multi-scheduler delivery uses the cell's
lazy `ArrivalIngress`, while N=1 retains the same prepared batch in the
process's arrival-owner claim without shared route installation. A typed notice
is only a prompt; `RunLease` and the resident `Action` own folding, retry, park,
and terminal classification. A shared exit or halt walk returns the move-only
terminal PID and directory claim to the physical owner, so it cannot empty a
lease through a borrowed owner context.

The [ArrivalIngress physical choice](../perf/runs/arrival-ingress-choice-2026-08-11.md)
selected the route mutex plus one lazy ingress-state mutex now used in selected
production. The latter owns
admission, staged work, accepted and observed frontiers, wake state,
reservations, and begun owner batches. A move-only wake claim and queued notice
are coalescible prompts. Candidate B's
packed wake word is rejected below the two-percent threshold with no requested-
byte density gain. Scoped Loom, deterministic faults, movement, close, lazy
N=1, real condition-variable waits, and 10K and 100K density evidence close the
safe physical choice. The direct cut joins real mailbox folding, OTP signal
effects, owner-batch recovery, close, weak-tombstone reuse, typed transport
shutdown, and the selected resident store without a parallel ingress owner.
Movement restamping and consuming transfer remain open.

- [x] Cut over cross-owner send, signal, alias, immediate-DOWN, system-task,
  hard-purge exit, and normal or dirty Rustler NIF delivery to one exact route
  transaction. Keep same-owner delivery resident-first with no shared lookup,
  and require receiver re-resolution before every exact wake action.

- [x] Implement the complete generation-stamped PID directory lifecycle:
  vacant, reserved, pending spawn, active, moving, closing, dead, reuse, route
  exhaustion, and reclamation. `ArrivalCell` remains stable while admission is
  valid.
- [x] Select the safe `ArrivalIngress` physical encoding. A route mutex gates
  lifecycle and lazy install. One lazy ingress-state mutex owns admission,
  staged work, accepted and observed frontiers, wake state, NIF reservations,
  and begun owner batches. A separate packed wake word is rejected below the
  performance threshold. Selected production now consumes the ingress through
  exact wake notices, the process-held arrival-owner claim, and the resident
  `Action` drain. Close and shutdown purpose-retire both posted and claimed
  accepted work.
- [x] Replace split process, task, route, home, membership, and migration
  ownership with the selected scheduler-local stable slot-id arena, one boxed
  resident body, and one exhaustive membership union. Cover post-seat pending
  plans, taskless residents, lazy out-of-line BEAM tasks, active Rust hosts,
  active fibers under ADR 0045's logical matrix. Pending BEAM owns the moved
  `SpawnIntent`; pending
  Rust hosts and fibers own the exact attachment plus their closed activation,
  generation, and cleanup baton. Generated and JIT continuations stay in the
  BEAM task. Do not add a generic native or standalone-continuation arm without
  a real owner and a fresh concrete representation, root, lifecycle,
  generation, and density packet. Local send and execution do not touch a
  shared ingress line. Use one simple checked and bounded growth policy that
  passes the integrated 10K and 100K density gate. Comparative growth tuning
  belongs to continuation. Selected arrival now uses one `ArrivalIngress` or
  the process's N=1 owner-local claim, with no second arrival queue or selector.
  At every slot-local message and
  signal wake, classify the lease's exhaustive `ResidentExecution` before
  acting: `ResidentExecution::PendingSpawn` retains work for activation, while
  `ResidentExecution::Active(ActiveExecution::Taskless)` consumes it through
  the owner-local taskless drain. Do not infer either state from the presence
  or absence of a separate pool task.
- [x] Extract the first narrow `ProcessServices` boundary for VM identity and
  registered-name operations before flipping resident storage. It cannot mint
  resident, ingress, close, or transfer authority. Named-node boot and the
  CLI's native-host collision checks now borrow that rooted service instead of
  raw resident storage. Boot-driver setup uses the same boundary for VM-domain
  validation and `whereis(user)` while resident preparation remains on the
  exact current owner.
- [x] Move boot-driver process preparation into the private direct-admission
  candidate. Snapshot the fixed initial-call atoms and optional registered
  `user` immediately before admission, install their fixed admission-home
  metadata before publication, and then reuse the one existing no-error
  liveness and run-queue tail. The boot controller retains no raw table or
  `ResidentOps` mutation, and ordinary direct spawn gains no selector.
- [x] Replace raw process-table authority in process-aware BIF and interpreter
  dispatch with exclusive call-scoped `ResidentOps`. At this packet boundary,
  the table was its sole implementation. The later production resident switch
  retained the same owned observations and exact current-resident provenance
  without exposing resident, collection, queue, movement, or storage.
- [x] Put every `ResidentOps` method behind one exhaustive private semantic
  backend. The precursor paired direct table binds with a safe higher-ranked
  callback path. Production now populates that borrowed callback table and
  context from `RunLease`. Both populations validate that a current pid and
  key name the same exact VM-local resident row before exposing operations;
  one private vtable dispatch adds no selector, allocation, retained backend
  state, or raw resident escape.
- [x] Replace scheduler-facing native-host table authority with one lexical
  `ResidentOps` bind. Keep reduction accounting, callback panic isolation,
  deferred-builder ordering, PID attribution, and wider scheduler exit cleanup
  unchanged. Bare-table host adapters remain only for low-level composition;
  production `ResidentStore` and `RunLease` provide the semantic backend.
- [x] Replace the bare scheduler Rust-host vector and its half of the generic
  child-drive gate map with one concrete `HostAttachmentStore`. Carry an exact
  VM-validated PID coordinate, full PID, directory generation, and independent
  attachment generation through preparation, PendingSpawn, activation,
  release or retry, drive, close, and teardown. Preserve insertion order,
  pending signal and limit inventory, GC exclusion, fast-resume quietness, and
  terminal drop behavior. Keep the remaining gate map and native-fiber
  registry fiber-only; do not claim the resident or fiber switches complete.
- [x] Replace every root system-host raw spawn and separate attachment install
  with one typed scheduler admission. Prepare process policy, pending tracking,
  native identity, and Active attachment capacity while private; publish the
  resident and seat the attachment before returning control. Preserve optional
  gen_server name-collision behavior through exact postpublication rollback,
  and clean failed starts before dropping user state. Keep the bare-table spawn
  adapter doc-hidden for low-level composition only.
- [x] Route native-child spawner installation through one layer-7 scheduler
  capability. Keep the table's sole current slot and exact absence,
  replacement, and stopped-scheduler behavior while deleting host runtime's
  raw setter access. The resident-store switch relocates that slot without a
  selector or parallel installation path.
- [x] Route boot-time native registration validation through one layer-7
  owned resident snapshot. End the scheduler's lexical `ResidentOps` bind
  before host runtime borrows atom or protected ETS state, and retain no raw
  resident-storage authority across that observation.
- [x] Replace the bounded graceful-shutdown poll's raw local-table and
  cross-owner liveness reads with one call-scoped `ResidentOps` bind and an
  owned `ResidentExitWatch`. Complete controller and `ac_tab` reads first, and
  carry no resident authority into the shutdown decision.
- [x] Move interactive init-started arm and completion into the scheduler.
  Mark the shared gate started before draining subscribers, validate and wake
  each exact live resident through one call-scoped `ResidentOps` bind, and
  delete the CLI's gate handle, raw lookup, and delivery transaction.
- [ ] Extend `ProcessServices` only as timer, resource, distribution, host,
  code, and topology consumers migrate. Those services cannot gain resident,
  ingress, close, or transfer authority.
- [x] Replace `SpawnChildFactory` and its split initialization, linking, reply,
  lease, and reap bridges with one exact typed transaction from private
  reservation through seating, activation, initialization, claim, or close.
  The constructor cannot receive unrestricted `&mut Scheduler`, and cleanup
  can span an already active child without becoming a second lifecycle.
- [ ] Close the BEAM `{scheduler, N}` spawn-option gap on the final resident
  owner. Current parsing validates `N` and then discards it, so a successful
  option does not select the requested scheduler. The final transaction must
  obtain target-owner Prepare before source Commit, then require target Ack
  before the spawning process observes success. Every failure must retire the
  private child, reservation, static route, and prepared target capacity
  without publication residue. This belongs after the `ResidentStore` cut:
  placement must seat the child directly in the final owner and membership
  authority, not add a writer or rollback protocol to the `ProcessTable`
  authority being deleted.
- [ ] Add feature-gated aggregate child-transaction counters with the boxed
  resident and `RunLease` cutover. Count pending admission, activation
  requests, claim delivery, consumption and loss, pending duration, ordinary
  owner drive, and exact close without adding steady-state resident probes.
- [ ] Replace raw substrate-query home routing with exhaustive typed effect,
  lifecycle, identity, VM-service, resident-inspection, and fanout operations.
  Bind each accepted request to an exact query generation and one terminal
  reply across movement, cancellation, close, and teardown.
- [x] Delete the two `Scheduler` accessors that handed out resident storage by
  reference. Production holds `ResidentStore` privately. Node drivers claim
  resident-independent distribution state through `Scheduler::dist_outbox()`,
  while configuration, boot validation, relationship flush, reconnect
  quarantine, and stopped-runtime observation use narrow scheduler or outbox
  operations. No raw resident-store replacement crosses the crate boundary.
- [x] Make `RunLease` the exclusive whole-store borrow for production
  interpreter execution, GC, yielding BIFs, native activation, inspection, and
  close. It owns the extracted box; minting withdraws queue membership and
  release republishes at most one token. Prevalidation, infallible consuming
  tails, armed-Drop `RecoveryPending` restoration, and generation validation
  are production. Consuming transfer quiescence remains part of the unchecked
  movement item below rather than a second lease authority.
- [x] Delete thief-selected split-record movement and select the simple
  local-only core fallback. Siblings retain no queue-token removal handle;
  pull, push, fresh-child rehoming, and offline evacuation are absent. An
  owner reported above `schedulers_online` still drives its complete local
  event loop and admits local descendants. Static placement is the only
  remaining `MigrationOverride` writer before exit cleanup.
- [ ] Add resident movement only through one consuming owner-grant transfer
  authority. The local-only fallback is sufficient for core. Cover movement
  and offline terminals with bounded non-failing recovery and consuming
  quiescence. Final thread owners terminalize and destroy pinned attachments
  before exit; generic recovery handles only movable residents or
  post-terminal cleanup. Pull, push, fresh-placement, balancing, and NUMA
  policy comparisons belong to continuation.
- [x] Replace selected `InboxProducer` and the routed delivery-wake prompt with
  the selected
  `ArrivalIngress`, joined to the already authoritative `RunLease` consumer.
  Join message and signal arrival, host and distribution ingress, timers,
  ports, traps, native completion, wake publication, source activity, close,
  and VM teardown before runnable publication. Keep scheduler controls on their
  separate lane. At N=1 retain one owner-local claim with routes disabled and
  no ingress allocation. Refuse movement while ingress is installed until the
  unchecked owner-grant item supplies restamping and transfer. Prove
  per-sender-target FIFO across supported paths,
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
  and is absent from manifest, load facts, and content equality. P3 roots one
  scope per VM; a future host-shared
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
  canonical helper and BIF ABI producers. Give the exact value to shared VM
  composition; the completed P3 owner now retains it in the scheduler
  `Environment`. Generic or inexact composition retains no plan.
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
- [x] P3: add one bounded, non-evicting, VM-local text owner rooted once in the
  shared scheduler `Environment` as ADR 0050's `NativeCodeService`. All
  schedulers in that VM share it. Its key remains VM-neutral and
  generation-neutral: identical current and old candidate bytes may share one
  artifact inside one VM, while separate VMs retain separate stores, maps, and
  provenance. Admit a raw-BEAM request only with canonical runtime identity and
  conservative pre-build mapped-byte and metadata-byte declarations. Reject
  placeholder identity and post-build-only admission. Keep a same-key
  construction join nonblocking for a scheduler, with interpreter fallback
  while the artifact is unavailable. Close admission before term-domain
  shutdown. Close terminalizes every admitted build even while a worker holds
  a permit, while the service remains closing until that worker/product
  lifetime witness retires. A final-insert RAII guard covers panic and
  abandonment. Exact live mapped and metadata product bytes are accounted from
  sealed-product creation, while transient peak remains historical evidence.
  Fixed slot payload bytes are exact; receipt, index, free-vector, allocator,
  and container byte costs are explicitly unavailable behind bounded counts
  and capacities. Concurrent shutdown callers wait for the same close
  completion before term-domain close, including backend unwind. The private
  unreachable proof request submits only compact inputs; no scheduler miss
  consumes it. Expensive keys and prepared builds remain on the bounded worker.
  P3 grants ownership and
  deduplication only: it has no entry address,
  `BindingOpen`, publication, invocation, or authority to alter the current
  per-scheduler compile and map path. Host-wide sharing and eviction remain
  continuation work.
- [x] P4 code-server seal prerequisite: pair the exact service backend and code
  server once during VM construction without creating a semantic VM identity
  or query surface. Prevalidate and reserve complete single and batch
  generation records before interpreter mutation. Retain one non-cloneable
  postcommit receipt through NIF bookkeeping, dispatch publication, the VM
  module-generation increment, and the code-cache epoch bump, then store one
  unissued `CommittedGenerationSeal` in each exact code-server generation.
  The entry strongly owns the prepared record while the receipt retains only
  a weak one-shot reference. Abandonment, route change, same-owner ABA, and
  teardown preserve or release interpreter state as appropriate but create no
  native authority and retain no receipt-owned VM lifetime.
  Raw commit, lookup, mirror, abort, failed `on_load`, stale or foreign
  completion, duplicate batch, and exhaustion create no seal. Current, old,
  replaced, purging, and retired records remain distinct and nonwrapping, and
  identical loads and equal-plan VMs retain separate authority.
- [ ] P4 binding directory: let the service mint a non-cloneable, one-shot
  `BindingOpen` late for one exact code-server capability and route.
  Consumption revalidates the service directory, VM, generation lifecycle,
  route, exact product, and runtime fingerprints before atomically publishing
  a complete binding. Do not open a logical or literal-free binding for
  `LegacyOwningAbi12`. `ProductNotSelected` and
  `LiteralOwnerSchemaUnavailable` remain the required typed blockers until C5
  selects the product and exact material owner.
- [ ] Make `CodeBinding` the exact service entry keyed by one code-server
  generation capability. It owns imports, helpers, dispatch, epochs,
  statepoint schema, and leases on compatible text and the code-server-owned
  literal owner. The code server remains the sole current/old, replacement,
  purge, and retirement authority and owns each exact module/literal owner.
  Give current and old separate bindings even for identical source bytes.
  Active generated activations, helpers, suspended continuations, parent
  continuations, exits, and statepoints own their typed binding leases; the
  service does not.
  Interpreter and feature-off local-fun invocation instead retains its exact
  callable-generation execution lease without manufacturing a native binding.
- [ ] After C1, the completed C3 resident cutover, and the minimum C5
  local-region packet, admit only its exact execution-word-safe product for
  committed-generation scheduled local `Call`, `CallOnly`, collapsed
  `CallLast`, and same-binding fused recursion through the first opened
  binding. Entry consumes production `RunLease`; yield or suspension returns
  it before publication, and resume consumes a fresh one. Make external,
  dynamic, fun, host, spawn, low-level VM, direct registration and boot, linked
  raw AOT, standalone raw entry, and cross-module native routes explicitly
  interpreter-only until later statepoints admit them.
- [ ] Prove current and old local bindings, reload, soft and hard purge,
  tracing, shutdown, stale publication, generation and binding-open
  exhaustion, same-binding recursion, two identical-byte generations in one
  VM, identical text candidates in separate VMs, and interpreter selection for
  every excluded route.
- [ ] Switch the exact first surface directly, then delete
  `LegacyPerHookBindingV1`, the global factory and binding registry, the
  thread-local hook, per-scheduler compiler text and dispatch lifetime,
  published raw-target lookup, the retirement graveyard,
  `LegacyOwningAbi12`, and every residual legacy product admission path. P3 and
  the legacy hook never build or map the same production request concurrently.
  This deletes residual source after 5b, not a live legacy backend.

P1 through P4 remain strictly ordered. The private inactive P1 loader, P2
closed artifact, P3 prerequisites, offline corpus evidence command, inert
production envelope, and bounded VM-local P3 store are now implemented. The
earlier C4 A+B product/key/manifest and static-selection slice alone
establishes none of these ownership packets. P1, P2, and the P3 prerequisites
use safe APIs, add no Cargo feature, and grant no invocation or publication
authority. The exact runtime identity exists only as inert VM composition
state. Fixed production byte caps, conservative admission count caps,
pre-build mapped-byte and metadata-byte declarations, and checked aggregate
reservation arithmetic feed only the unreachable store. The P4 code-server
seal prerequisite is implemented; its binding directory remains later.
ADR 0050 selects the initial semantic extent and direct-cutover
sequence; the initial C5 packet still selects its exact product. Implementation
requires representative lifecycle, performance, fault, isolation, and
interpreter-fallback evidence. Fresh ADR 0009 evidence remains required for the
selected C1- and C3-compatible unsafe execution boundary, whose initial
activation is default-off unless its own ADR explicitly proves and selects a
different default.
Linked process-image text cannot become a
`TextArtifact` through a raw-pointer wrapper; later AOT submits its closed
object and manifest through the same service.

Before C1, the default hook keeps `LegacyPerHookBindingV1` and its current per-
scheduler compile and map behavior. P3 proof work must not run beside that hook
for the same production request. C1 then removes owning-term native authority
and disables generated execution, leaving an explicit interpreter-only
interval. Canonical runtime identity, evidence-backed byte caps, conservative
admission count caps, pre-build mapped-byte and metadata-byte declarations,
and checked aggregate reservation arithmetic remain inert while C3 cuts
resident, queue, and run authority to production `RunLease`. Only after C1,
C3, and the minimum C5 packet may the new product consume a P4 `BindingOpen`.
Fun terms retain VM and logical `ErlFunEntry` identity, never an
`Arc<TextArtifact>` or a callable-generation owner. Dormant clone and drop pin
neither callable-generation nor native binding leases. At invocation, the
selected bytecode, `apply/2`, higher-order, and interpreter-backed callback
routes ask the code server to choose current first and old only when a distinct
current generation does not own that logical entry. Their structural execution
owner retains the returned lease. `spawn(Fun)`, `HostOp::ApplyFunNative`,
generated binding, and universal MFA leasing remain outside C1. Service
publication consumes P4 `BindingOpen`. Only admitted generated execution
additionally acquires an activation-owned `CodeBindingLease` and consumes
production `RunLease`; miss or refusal uses the interpreter without a partial
binding.

### C5: complete one production native semantic vertical

- [x] ADR 0050 selects the sole VM-local text and binding authority and the
  semantic extent of its first scheduled local-call region. It makes
  `LegacyOwningAbi12` ineligible and deliberately does not invent the new
  product's ABI number or name. The code server keeps generation lifecycle,
  each exact module/literal owner, and the committed capability. Activations
  and continuations own binding leases.
- [ ] After C1 and completed C3, accept the initial C5 local-region packet
  selecting the exact execution-word-safe product identity, ABI, runtime,
  code, frame, entry, and context provider tuple, canonical statepoint
  fingerprint and independent verifier, persistent discriminant, roots,
  reductions, production `RunLease` consumption and return, yield, resume,
  typed exits, and fresh ADR 0009 evidence. Initial activation is default-off
  unless this packet explicitly closes the default-on evidence decision.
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
- [ ] Commit useful branch checkpoints promptly, including incomplete or
  known-red states. Use targeted affected checks while iterating. Batch
  `just gate` and workspace nextest at integrated candidates, then run one full
  `just preflight` before accepting the integrated deletion series.

The first quiet-host baseline after this checkpoint belongs to continuation.
Core work uses structural counters and hard density evidence rather than
delaying authority deletion for another optimization loop.

## Temporary runtime shim ledger

ADR 0048 permits only one-way, state-free source adapters marked by the exact
full comment line `// TEMP_RUNTIME_SHIM(<domain>/<kebab-id>)`. The central
[runtime shim ledger](runtime-shim-ledger.toml) contains only `[[shim]]` rows
with `id`, `path`, `owner`, `plan`, and `delete_when`. Deletion rationale lives
there once. The file has `schema_version = 1`, requires a durable kebab-case
role as `owner`, and admits no unknown or missing row field. Each `plan` names
an indexed, canonical `docs/plans/**/*.md` regular file. Marker and row IDs are
unique and form a strict path-checked bijection.

The implementation commit that first adds a source marker adds its row in the
same commit. The commit that satisfies `delete_when` removes both. Existing
production owners waiting for an atomic switch are deletion targets, not
shims, and permanent OTP, Rustler, wire, or public semantic compatibility does
not enter this ledger. The existing compatibility root-scan seam carries the
one source marker and matching ledger row. `cargo xtask check-runtime-shims`
now enforces the strict schema, marker grammar, unique IDs, exact tracked
source paths, and marker-row bijection through the routine integrity paths.

- [x] Add `cargo xtask check-runtime-shims` in its own reviewed bootstrap
  commit, then route it through `just integrity`, `just gate`, and preflight.
  It validates marker grammar, exact TOML fields, unique IDs, exact source
  paths, and the marker-row bijection. Reviewers enforce each row's exact
  `delete_when` condition until a separately designed check can prove it.

## Evidence and bridge-deletion matrix

A temporary source shim may exist only while it is monotonic, family-specific,
counted, and owned by a deletion row. Existing authorities in the matrix are
atomic-switch deletion targets, not shims. A growing generic compatibility
layer stops the wave.

| Boundary | Required production evidence | Core bridge or ceiling deleted | Evidence status |
| --- | --- | --- | --- |
| Execution word | Layout and provenance properties, invalid-word rejection, complete holder inventory, zero clone and drop counters in running and stopped movement | Owning `Term` in VM storage, ambient allocation mode, address-bit ownership, term-family movement dispatch | Selected ProcessHeap, mailbox, exception, yielding, and root-inventory consumers exist. Remaining holders and default production still block complete authority. |
| Lists, tuples, heap | Real fixtures, OTP differential, minor, major, and full moving GC, exact rewrite poisoning, allocator, density, and pause counters for the safe production backend | Old cons slab, shared-cons flag, tuple owner arm, tuple and stable-box ledgers, old constructors and scanners, and the incompatible old arena | The selected ProcessHeap and complete-root family coordinators are production consumers. The safe default collector, complete carrier coverage, and final V1 cut remain open. Optional unsafe competition and policy tuning are continuation work. |
| Fragment and public roots | Complete builder, seal, transfer, copy, share, and retire lifecycle; exact root-offset and manifest conservation; exhaustive 5b conversion of spawn, host/public, distribution, ETF, timer, scheduler-I/O, ETS, persistent-term, port/socket/native-inbox/resource, config, tracing/registry, literal/metadata/debugger/loader, process, signal, and completion carriers; large HAMTs and deep backlogs; complete ownership accounting; heap-only 5b | Generic graph-shaped `OffHeapTerm`, owning-`Term` conversion, repeated cross-home graph materialization, copied call-arena terms | Selected Fragment, `OwnedTerm`, cohort, and direct-build transactions install through complete-root ProcessHeap coordinators. The historical attachment packet informs optional 5c work and selects no schema. Complete 5b boundary adoption and the remaining memory ledger are missing. |
| PID and resident | Loom lifecycle and reuse, fault injection, one-owner conservation, safe transfer proof, local-path counters, process-density slopes | Split process and task owners, duplicate home and route keying, by-value resident transfer | The selected process layer joins nonwrapping PID, `+P`, generation-stamped lifecycle and route pins, lazy `ArrivalIngress`, N=1 owner-local batches, scheduler-local `ResidentStore`, boxed resident bodies, exhaustive membership, `ResidentOps`, and whole-store-borrowing `RunLease`. Deterministic close, teardown unwind, reuse, failed installation, fault, conservation, and value-layout evidence are present. `HostAttachmentStore` owns exact Rust-host attachment generations, and root system hosts use joined resident plus Active-attachment admission with rollback. Fiber attachment completion, movement, consuming transfer, bounded baseline growth, and full process-density slopes remain missing. Comparative growth policy is continuation work. |
| Ingress, wake, transfer | Sender-target ordering across path changes, drain-before-park, close and offline races, no stranded work, FIFO and priority fixtures, balancing counterfactuals | Thief-popped migration, Boolean or duplicate wake meanings, stale scheduler producer lookup | Selected production uses one mutex cohort for accepted and observed frontiers, wake claims, coalescing, close, and lazy routed installation. N=1 uses the process's same owner claim with routes disabled. Typed notices revalidate into the resident `Action`; transferable reply routes survive owner callbacks; shutdown returns and classifies queued notices. The selected `InboxProducer`, delivery `Wake`, and `StableIngress` bridge are deleted. `MigrationOverride`, movement restamping, consuming transfer, and their balancing evidence remain open. |
| Text and binding | Real independently reclaimable text and material maps; closed loader and accounting evidence; key-v2/manifest-v1 classification; bounded VM-local store ownership and available-byte accounting; code-server-owned generation capability; service directory with separate identical-byte current/old bindings; activation-owned leases; reload, purge, stale publication, two-VM isolation, and stopped-token density; fresh default-off product evidence | Current `LegacyPerHookBindingV1`, per-scheduler compilation and text caches, raw handle lifetime, raw-address registry, retirement graveyard | P1, P2, and the unreachable P3 store exist. P3 proves fixed-cap admission, exact artifact ownership, singleflight, synchronized close, fault terminals, exact retained-product and slot-payload accounting, typed-unavailable container overhead, sibling sharing, and two-VM isolation. Complete physical and RSS conservation remain unclaimed. The code server retains exact postcommit generation seals, and C3 production `ResidentStore` and `RunLease` are complete. The P4 directory, new product, portable-image activation and material-owner join, and binding evidence remain missing. Slice 5b first removes legacy production admission. |
| Statepoint and roots | Descriptor mutation rejection, exact dynamic roots and spills, forced movement, arbitrary inputs, all typed exits, production `RunLease` consumption and return across entry, yield, suspension, resume, and exit, panic and failure injection | Permanent 1,024-word process X widening, broad allocation-extent scanning on admitted code, untyped frame status paths | C3 supplies production `RunLease`, and selected roots use the ExecutionWord inventory. The runtime admission certificate and generated consumer remain missing. |
| Calls and re-entry | Nested and tail call fixtures, parent and child moving GC, yield, migration, exception, tracing, reload and purge while retained | Machine-stack-bound semantic continuation, bespoke recursion and re-entry status, whole-region replay | Detailed protocol is selected; same-process parent continuation is not implemented. |
| Correctness and density | Independent interpreter state differential, real pinned-OTP differential, 10K and 100K process rows, safe-host increasing counts, one-VM and two-VM memory | Additive duplicate owners and fixed per-process native storage | Several component packets exist; the integrated packet is missing. |
| Unsafe and integration | Fresh ADR 0009 evidence for the canonical B5 foundation and generated ABI; safe resident transfer proof; sanitizer or equivalent checks; final gate and preflight | Superseded unsafe arena and migration justifications | B5 retains its selected audited evidence. A replacement unsafe collector is not a core prerequisite. Resident transfer, generated ABI, and integrated proof remain missing. |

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

The integrating maintainer applies ADRs 0048 through 0050, settles the
copyable-word correction, schema versions, direct-cutover boundaries, holder
and frontier inventories, and the evidence, shim, and deletion ledgers. Lanes
may add read-only inventories and tests, but no production constructor,
resident, or native emitter changes before the contracts agree.

### Wave 2: independent prerequisites

The completed prerequisite wave closed B5's exact layout and durable-owner
proof, the process topology and resident-store decisions, and the bounded P3
store. Its portable loader and IR image preserves literal and fun provenance,
but destination activation, import, and module-generation ownership remain the
current boundary. These tasks do not share representation kernels.

### Wave 3: exclusive term and fragment production vertical

With the rejected B4 and tournament scaffolding deleted, the selected lower
composition now includes ProcessHeap-embedded B5, ExecutionWord root
inventory, and complete-root Fragment, `OwnedTerm`, cohort, and direct-build
coordinators. One owner completes the direct 5b durable-holder switch and one
safe default production collector from that checkpoint. Optional 5c, heap
policy, and unsafe collector competition remain closed until continuation.
Other lanes may continue non-overlapping compiler-fact, lifetime, fixture, and
measurement work. No other worker edits term encoding, constructors, root
traversal, fragment representation, or the collector during this wave.

### Wave 4: resident and code-lifetime convergence

The process owner has switched the directory, `ArrivalIngress`, N=1 owner-local
arrival, typed notice shutdown, scheduler-local resident store, boxed resident
body, queue membership, and whole-store-borrowing `RunLease`. This wave now
closes movement and owner-granted transfer. In parallel, the code-lifetime
owner retains ADR
0050's completed unreachable P3 store and code-server seal prerequisite, then
integrates the remaining P4 capability-keyed binding transaction as an
unreachable proof keyed by code-server capabilities. It opens no binding and
retains no owning-term production route after C1.

### Wave 5: serial native join

After C1 and the remaining binding capability, one native-kernel owner selects
and proves the minimum C1- and C3-compatible default-off local-region product,
statepoint, roots, reductions, production `RunLease`, yield, resume, and typed
exits. It then opens ADR 0050's exact scheduled local-call surface, routes all
excluded forms to the interpreter, and deletes residual legacy product, global,
thread-local, per-scheduler, raw-address, and graveyard source.
That switch joins the next integrated candidate, where `just gate` and
workspace nextest run together. The same owner then joins the production word,
roots, fragment and literal leases, resident and `RunLease`, compiler facts,
text, and binding into the complete `gen_server` vertical. The nested call,
tail call, and same-process re-entry proof close semantic frame ownership before
any physical engine or call-convention tournament resumes.

### Wave 6: deletion and integrated evidence

Owners close their matrix rows, delete superseded bridges and shim rows, and
update durable documentation. The integrator runs one final fresh-eyes bridge
audit and one serialized full preflight. Passing that checkpoint opens the
continuation plan, whose first scheduling pass records the new quiet-host
baseline before choosing policy work.

## Exclusive kernel ownership

The agent pool is parallel around a kernel, never inside competing edits to the
same authority.

| Kernel | Exclusive production owner | Work that may proceed in parallel |
| --- | --- | --- |
| Term encoding, heap, collector, roots | Term-kernel owner | Process frontier inventory, native compiler facts, code-lifetime backend proof |
| Fragment representation and detached conversion | Same term-kernel owner during the full 5b cut; later continuation policy remains serialized with representation edits | Public API compile fixtures and subsystem boundary inventories after interface freeze |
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

This is the completion gate for the broader C0 through C6 architecture
program, not the file 02 acceptance gate. File 02 stops after the C1 default
switch, deletion, and validation closeout described by the current plan; C2
policy, later C3 movement, and C4 through C6 remain here for their own work.

Core structural convergence passes only when all statements below are true at
the same revision:

1. Every running and stopped VM term location holds the same `Copy`, no-drop
   private execution word under the sole coallocated B5 owner. Every reachable
   durable subsystem boundary uses that word, canonical Fragment, or an exact
   named owner; generic `OffHeapTerm` and owning-`Term` conversion authority are
   gone in 5b. Remaining family owners are reachable only through exact heap or
   manifest descriptors. B4 and tournament scaffolding are gone. Public Rust
   still has safe natural owned and borrowed terms outside VM storage.
2. Lists and tuples use the safe production collector under the same word and
   root contract. Slice 5b switched the heap and mailbox with heap-copy-only
   ingress and no attachment arm. The complete Fragment lifecycle and manifest
   law pass, hard density is accepted, and the old list, tuple, slab, ledger,
   incompatible arena, and generic detached paths are gone. Optional 5c,
   Fragment and heap policy, and unsafe collector competition remain closed for
   continuation.
3. One PID directory, stable arrival authority, boxed resident, queue
   membership, `RunLease`, wake protocol, and owner-granted transfer handle
   every production child request, substrate query, ingress, control, close,
   offline, and migration frontier. Lease minting consumes queue membership,
   pinned final-thread attachments terminalize before owner loss, and duplicate
   owners, unrestricted child factories, raw query routing, and thief-selected
   transfer are gone.
4. One VM-local text and binding service serves all schedulers. Its
   `TextArtifact` owns a real independently reclaimable text map and optional
   material map by value,
   plus an exact closed-graph ledger. Platform unwind registration is either
   typed `NotRegisteredForProduct` for the selected product or owned and
   deregistered before unmap. The code server alone owns generation lifecycle;
   the service directory is keyed by its exact capabilities; activations and
   continuations own `CodeBindingLease`; and every native entry consumes
   production `RunLease`. Those authorities cover every admitted publication,
   activation, statepoint, parent continuation, suspension, exit, reload,
   purge, tracing, late compile, and shutdown path. Every excluded route
   demonstrably selects the interpreter. The replacement product is
   default-off unless a separate evidence-backed decision selects otherwise.
   Global, thread-local, raw-address, graveyard, and per-scheduler text
   ownership are gone.
5. The real `gen_server` vertical passes with arbitrary migrated terms, moving
   GC, exact roots, typed effects and exits, migration, takeover, Rust interop,
   one nested call, one tail call, and same-process re-entry through a
   process-owned parent continuation. The interpreter remains independent and
   pinned OTP agrees on BEAM-visible behavior.
6. Counter conservation, fault and concurrency tests, safe production
   collector proof, process-density packets, one-VM and two-VM isolation,
   documentation, bridge audit, integrated-candidate gate and workspace
   nextest, and the one final preflight all pass. The shim ledger is empty.
   Continuation begins by recording the quiet-host baseline and updating the
   active performance frontier.

If any statement is false, work remains in this broader plan, but that does not
extend file 02 past its C1 boundary. Passing the checkpoint does not claim that
a deferred term family, physical native engine, host-wide text store, placement
policy, or public AOT product is complete. It makes those follow-on changes
safe to pursue without preserving the discarded structural ceilings.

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
