# Runtime replacement unsafe boundary inventory

Status: Selected by the
[runtime architecture ceiling-removal plan](../plans/runtime-architecture-ceiling-removal.md),
with the C0 inventory closed. Exact native product and static catalog
classification are active, while the replacement unsafe owners in this ledger
are not implemented.

ADR 0049 supersedes this inventory's RegionSet tournament disposition.
Coallocated B5 is the sole selected 64-bit foundation representation in
`execution_word/region_set/storage.rs`; there is no production feature, safe
physical peer, selector, or shadow owner. The rejected source, feature, and
tournament scaffolding are deleted. Ordinary algorithmic unsafe work remains
fully governed by ADR 0009.

ADR 0050 fixes the native rows below. The code server owns generation
lifecycle and each exact module/literal owner. One VM-local
`NativeCodeService` owns the bounded text store and capability-keyed binding
directory and mints `BindingOpen` only from an exact code-server capability.
Active activations and suspended continuations own `CodeBindingLease`. The
current legacy product remains executable until Slice 5b deletes every
production admission and creates an interpreter-only era. Only after C1,
completed C3 with production `RunLease`, and minimum C5 may the narrow new
default-off product open. Any row below that assigns generation or literal
ownership to a binding, extends the legacy bridge until P4, or converts every
route is superseded by this split.

This is the C0 ledger for unsafe runtime seams that C1, C3, C4, and C5 must
delete or recertify. It records current code, not permission to add unsafe
code. Current measurements, Miri runs, and accepted ADRs do not certify a
replacement operation. Every replacement performance-unsafe path must pass
[ADR 0009](../decisions/0009-feature-gated-unsafe-performance.md) afresh before
production adoption.

This ledger deliberately does not repeat normal safe entry routes:

- The [execution-word holder and detachment inventory](term/execution-word-holder-inventory.md)
  owns ordinary `Term`, `OwnedTerm`, `OffHeapTerm`, message, task, and root
  holders. This page records only the unsafe kernels under those routes.
- The integrated
  [process ingress and control frontier inventory](process/process-ingress-control-frontier-inventory.md)
  owns normal ingress, control, ordering, generation, domain, and close routes.
  Process records here cover only unsafe movement or raw execution adapters.
- The integrated
  [native publication frontier inventory](native/native-publication-frontier-inventory.md)
  owns normal artifact, manifest, generation, binding, and publication entry
  routes. This page records only executable memory, raw ABI, raw context,
  materialization, invocation, and statepoint replacement seams.

Together, this ledger and its integrated companions close the broader C0
inventory row. Implementation, evidence, deletion, and production-adoption
gates remain open.

Necessary OS and library FFI unsafe governed by
[ADR 0021](../decisions/0021-necessary-ffi-unsafe-carve-out.md) is outside
this ledger when C1, C3, C4, and C5 neither retain nor replace its owner.
Test-only calls that construct values through a production arena seam stay
with that seam rather than receiving a second row. Unsafe hidden inside a
dependency is also not a DREAM operation, although U13 still records DREAM's
ownership and accounting obligations for Cranelift executable memory. A later
design that moves any excluded operation across one of the selected
authorities must add a row before implementation.

## Reading the records

Each record uses one or more audit flags:

- `GATED`: the current unsafe operation is behind a per-crate feature.
- `UNGATED`: DREAM compiles the current unsafe operation without a local
  opt-in feature. The replacement must delete it or name and justify an exact
  policy category before adoption.
- `INVERTED-GATE`: a safe opt-out suppresses the unsafe implementation, but
  no positively named unsafe feature selects it.
- `INERT`: a safe crate stores unsafe ABI vocabulary or raw values but neither
  dereferences nor invokes them.
- `PLANNED`: no production unsafe operation exists yet.
- `EVIDENCE-ONLY`: an accepted ADR permits a default-off raw tournament, but
  no production composition, constructor, or authority can reach it.
- `FEATURE-OPEN`: the selected design has not named the replacement feature.
- `OWNER-OPEN`: current design evidence cannot map the seam to one exact final
  owner. C0 or the named later ADR must close that choice.

The runtime trust model applies throughout. Runtime pointer kernels may trust
only words and bookkeeping produced by DREAM after loader validation. They are
not a hostile-tenant boundary. Malformed words, artifacts, manifests, or
statepoint facts must fail before DREAM dereferences or invokes them. A
separate process and OS sandbox would be required for hostile workloads.

## Term words, ownership, and regions

### U01: current tagged-pointer and owning-word kernel

Flags: `UNGATED`.

- Current operation and invariant: `tagged` reconstructs strict-provenance raw
  boxed and cons pointers from tagged words, creates references, mutates cells,
  and reconstructs `Box`, `Rc`, or `Arc` ownership for take, drop, and clone.
  Every caller must supply a correctly tagged, aligned, live word with the
  ownership mode expected by the selected representation.
- Current gate and default: `dreamvm-term` defaults to no features. Its
  `tagged` module has a local `allow(unsafe_code)` in every build, so the kernel
  has no per-crate off switch.
- Present owner and evidence: `dreamvm-term` owns the representation under ADR
  0013. The module safety contracts, Miri runs, and tagged-word tests certify
  the current owning `Term` implementation only.
- Selected future owner or capability: ADR 0041 selects private `ExecutionWord`
  storage and owner-scoped `RegionSet` projection. `RegionSet`, not a word or
  public handle, must prove the allocation is live before deriving a pointer.
- Fresh evidence required: provenance tests, invalid-word rejection, complete
  family property coverage, Miri, and moving-collector differential evidence
  are required. If an unsafe projection is selected for performance, its safe
  comparator and representative benchmark must pass ADR 0009 afresh.
- Deletion or recertification condition: delete owning pointer reconstruction
  from execution slots and all family drop glue there. Recertify only the
  smallest `RegionSet` projection kernel that remains after C1.
- Trust, multi-VM, and density risk: a word from another VM, another region
  set, or a dead generation can turn a structurally valid address into UB.
  Projection and retain or release costs occur on the densest term paths.
- Exact source evidence: `crates/dreamvm-term/src/lib.rs` (`mod tagged` and its
  local lint allowance), `crates/dreamvm-term/src/tagged.rs` (`boxed_ptr`,
  `cons_ptr`, `boxed_ref`, `boxed_mut`, `boxed_take`, `boxed_drop`,
  `boxed_clone_word`, `cons_ref`, `cons_mut`, `cons_take`,
  `match_context_mut_unique`, `drop_word`, `clone_word`, and
  `deep_copy_word`), and
  `crates/dreamvm-term/Cargo.toml` (`default = []`).

### U02: default cons slab pool and cross-thread reclamation

Flags: `UNGATED`, `INVERTED-GATE`.

- Current operation and invariant: the default non-arena cons path allocates
  from raw slab slots, threads an intrusive free list through uninitialized
  storage, and sends remote frees through process-global slab metadata.
  `SlabStore` and `Shared` assert `Send` and `Sync`; the live-count and
  `remote_free` protocol must keep a slab alive until its last cross-thread
  cell is released.
- Current gate and default: `safe-cons-box` opts out to `Box`. When neither
  `safe-cons-box` nor `unsafe-arena` is selected, `cons_pool` is compiled by
  default. There is no positively named unsafe feature for this kernel.
- Present owner and evidence: `dreamvm-term` owns it. ADR 0009 records the
  safe-box comparator, sieve result, Miri coverage, and the repaired
  cross-thread teardown UAF for this exact pool.
- Selected future owner or capability: ADR 0041 and C1 select the flat-region
  `RegionSet` heap and explicit external-owner descriptors. The old cons pool
  has no authority in the completed execution-word design.
- Fresh evidence required: the replacement allocator and collector need their
  own safe comparator, representative allocation and traversal benchmark,
  density and pause packet, Miri, sanitizer or equivalent run, and
  safe-versus-unsafe behavior proof. The pool's result does not transfer.
- Deletion or recertification condition: delete `cons_pool` when migrated cons
  cells are region-owned. If any general-purpose pooled cons representation
  remains outside process regions, give it a positively named feature and
  recertify its exact ownership protocol.
- Trust, multi-VM, and density risk: a stale slot or early slab release is UAF;
  a double return corrupts the free list. Process-global registry state can
  couple otherwise separate VMs, and slab slack dominates small-process
  density.
- Exact source evidence: `crates/dreamvm-term/src/lib.rs` (the `cons_pool` cfg),
  `crates/dreamvm-term/src/cons_pool.rs` (`SlabStore`, `Shared`, `slot_ptr`,
  `push_free`, `free_local`, and `free_cell`),
  `crates/dreamvm-term/Cargo.toml` (`safe-cons-box`), ADR 0009 section
  "Default slab-backed cons pool", and
  [C4 cons arena](term/c4-cons-arena.md).

### U03: detached `OffHeapTerm` thread-safety assertion

Flags: `UNGATED`.

- Current operation and invariant: `OffHeapTerm` has unconditional unsafe
  `Send` and `Sync` implementations. They rely on recursive detachment having
  removed process-region pointers and thread-local `Rc` ownership before the
  value crosses threads.
- Current gate and default: there is no feature gate. The type and unsafe
  implementations compile in the default `dreamvm-term` build.
- Present owner and evidence: `dreamvm-term::off_heap` owns the private field
  and documents construction through detachment. There is no separate ADR 0009
  performance certification for these unsafe implementations.
- Selected future owner or capability: ADR 0041 selects `Fragment` and
  `DetachedTerm`, with exact manifests and explicit external leases. The term
  holder inventory owns their normal safe routes.
- Fresh evidence required: prove manifest completeness, no process-region or
  `Rc` escape, exact final release, and cross-thread teardown. Benchmark and
  density evidence belongs to any performance-based fragment representation;
  an unsafe `Send` or `Sync` assertion still needs a direct soundness review.
- Deletion or recertification condition: Slice 5b deletes generic
  `OffHeapTerm` transfer authority after every family and durable holder has an
  exact Fragment or named-owner manifest and scanner. C2 cannot retain or
  recertify the generic owner.
- Trust, multi-VM, and density risk: a missed nested owner can expose a dead
  process region on another thread. VM identities must be recanonicalized, and
  shared graph ownership can amplify reference counts and retained bytes.
- Exact source evidence: `crates/dreamvm-term/src/off_heap.rs`
  (`OffHeapTerm`, `unsafe impl Send`, and `unsafe impl Sync`),
  `crates/dreamvm-term/src/lib.rs` (unconditional `off_heap` module), and
  `crates/dreamvm-term/Cargo.toml`.

### U04: legacy process arena, TLS installation, and region kernel

Flags: `GATED`.

- Current operation and invariant: `Arena::for_region` creates a build view
  over a raw region, `enter_current_arena` publishes a raw region pointer in
  thread-local state, and `arena_kernel` performs bump allocation, tagged-word
  reconstruction, boxed interior-slot visits, forwarding, and raw cons access.
  Exclusive region ownership, live allocation extents, correct pointer tags,
  and guard-scoped TLS installation must all hold.
- Current gate and default: `dreamvm-term/unsafe-arena` is off in the term
  crate's direct default and mutually exclusive with
  `term-heap-kernel-migration`. Higher-level shipped feature sets currently
  enable the legacy arena.
- Present owner and evidence: `dreamvm-term` owns the kernel under ADRs 0009
  and 0013. Existing tests and arena evidence apply to this bit-48-era region
  and TLS protocol only.
- Selected future owner or capability: ADR 0041 selects `RegionSet`, flat
  regions, and non-cloneable execution and collection authority. C1 selects
  `RootInventory` as the only complete root adapter.
- Fresh evidence required: the replacement arena needs an ADR 0009 safe
  comparator, at least the required representative performance improvement,
  Miri, sanitizer or equivalent evidence, property and differential tests,
  density accounting, and minor, major, and full-movement pause packets.
- Deletion or recertification condition: delete ambient TLS installation, the
  old slab layout, bit-48 assumptions, and the stable-box ledger. A new arena
  kernel may retain the feature name only after the new operation and evidence
  are reviewed as a new boundary.
- Trust, multi-VM, and density risk: incomplete roots, an aliased collection
  authority, or a stale TLS pointer causes UB. A region from another VM must
  never validate a direct word. Region reserve, commit, slack, and metadata
  are first-class density costs.
- Exact source evidence: `crates/dreamvm-term/src/arena.rs`
  (`Arena::for_region` and `enter_current_arena`),
  `crates/dreamvm-term/src/arena_kernel.rs` (`from_word`,
  `visit_boxed_interior_slots`, `ConsPtr`, `Slab`, and `region_bump`),
  `crates/dreamvm-term/src/lib.rs` (`unsafe-arena` cfg and feature conflict),
  and `crates/dreamvm-term/Cargo.toml`.

### U05: execution-word address candidate and future projection

Flags: `PLANNED`, `FEATURE-OPEN`.

- Current operation and invariant: the private `ExecutionWord` proof facade
  preserves a `NonNull` address as a structural direct-word candidate;
  decoding checks tags, null, alignment, widths, owner slots, and offsets. It
  deliberately does not derive provenance or dereference the candidate. The
  GC proof backend exercises schema and owner extents without becoming
  production projection.
- Current gate and default: `dreamvm-term/term-heap-kernel-migration` is off by
  default and cannot coexist with `unsafe-arena`. The current implementation is
  safe Rust. No production projection feature has been selected.
- Present owner and evidence: the private `dreamvm-term::execution_word`
  module owns the schema; `dreamvm-gc::execution_word_proof` owns
  rejection-only proof exercises. ADR 0041 explicitly withholds production
  authority from these probes.
- Selected future owner or capability: `ExecutionWord` plus the owning
  `RegionSet` must validate allocation kind, live extent, generation, and
  external-owner descriptor before projection. The exact owner is selected;
  the final unsafe feature and kernel shape remain open.
- Fresh evidence required: exhaustive encode/decode and invalid-word tests,
  strict-provenance projection proof, moving-root rewrite, external-owner
  exhaustion, multi-VM rejection, and a density packet are required. Any
  performance-unsafe direct projection needs fresh ADR 0009 evidence against
  the safe backend.
- Deletion or recertification condition: the proof feature remains
  non-production until C1 binds the selected private word to one owner-scoped
  projection capability. Delete direct address candidates that cannot be
  validated by that capability.
- Trust, multi-VM, and density risk: alignment and shape are not liveness.
  Treating a candidate as a pointer before owner validation would permit
  cross-VM or stale-generation UB. A VM-global address registry is forbidden;
  projection must stay O(1) without per-word ownership inflation.
- Exact source evidence: `crates/dreamvm-term/src/execution_word.rs`
  (`ExecutionWord::direct`, `direct_address`, `from_raw`, and `decode`),
  `crates/dreamvm-term/src/lib.rs` (feature conflict),
  `crates/dreamvm-term/Cargo.toml` (`term-heap-kernel-migration`), and
  `crates/dreamvm-gc/src/execution_word_proof.rs`.

### U05A: shadow tagged-pointer address resolver

Flags: `GATED`, `PLANNED`, `FEATURE-OPEN`.

- Current operation and invariant: the address tournament reconstructs a raw
  pointer from a shadow tagged word with `with_exposed_provenance`, then uses
  pointer addition and `read` to load flat object words. Its private builder,
  immutable fixed extents, owner lifetime, and index validation must keep every
  load within one live shadow allocation. It changes no production `Term`.
- Current gate and default: `dreamvm-term/term-address-tournament` is off by
  default and gates the locally allowed unsafe module. This is an experiment
  gate, not a production unsafe feature or an ADR 0009 adoption decision.
- Present owner and evidence: `dreamvm-term::address_tournament` owns the
  shadow resolver and compares tagged pointer, relative offset, and hybrid
  candidates over identical logical graphs. Its packet is decision evidence
  only.
- Selected future owner or capability: ADR 0041 selects canonical direct
  `ExecutionWord` values projected only through the owning `RegionSet`. The
  exact production projection owner is known; whether its minimal provenance
  kernel needs a distinct feature or remains part of the canonical tag kernel
  must be recorded when C1 implements it.
- Fresh evidence required: production storage must replace the private shadow
  builder in provenance, bounds, stale-generation, wrong-space, movement, and
  external-owner tests. A necessary canonical projection needs a direct
  soundness audit; any swappable unsafe optimization needs fresh ADR 0009
  comparison and benchmark evidence.
- Deletion or recertification condition: delete the tournament after the
  production `RegionSet` projection and its evidence land. Do not promote its
  raw resolver or lifetime phantom as production authority.
- Trust, multi-VM, and density risk: the shadow graph is internally generated
  and cannot model hostile or stale runtime words by construction. Production
  must reject another VM's region and dead generations without a global lookup
  or per-word owner field.
- Exact source evidence: `crates/dreamvm-term/src/lib.rs`
  (`term-address-tournament` cfg and local unsafe allowance),
  `crates/dreamvm-term/src/address_tournament.rs` (`PointerResolver`,
  `PointerObject`, `with_exposed_provenance`, and `ObjectAccess::load`),
  `crates/dreamvm-term/Cargo.toml`, and the
  [term address tournament](../perf/experiments/term-address-tournament.md).

### U05B: selected RegionSet storage kernel

Flags: `GATED`, `PLANNED`.

- Current operation and invariant: the selected B5 precursor performs checked
  coallocated layout, partial initialization, projection from allocation
  provenance, stopped relocation, root and interior rewriting, rollback, and
  exact retirement inside one private module. Its safe nonrecursive Fragment
  planner and private transaction copy the closed immediate, tuple, cons,
  float, bignum, VM-local Ref/Port/Pid, self-describing NativeRecord, and
  validated Binary/BitBinary, Resource, and MagicRef cohort into a complete
  replacement allocation.
  Binary placement stays safe: inline values use direct words, while each
  joined leased locus adds one direct window and one fresh cold support slot.
  Each joined Resource locus adds only one fresh cold `0x87` descriptor and
  qualified `INITIAL` slot, preserving the exact Arc and open or closed state
  without invoking explicit close.
  Each joined MagicRef locus adds only one fresh cold `0x84` descriptor and
  qualified `INITIAL` slot, preserving the exact Ref and payload shell without
  invoking save or recovery.
  The private cold `0x84` MagicRef record safely owns one exact `Ref` and
  complete `MagicPayload`. Internal references must match the B5 VM, while
  External references preserve their retained incarnation provenance. Its
  relocation and retirement paths never invoke the optional save or recovery
  hooks.
  NativeRecord
  metadata and value planning remains safe and adds no raw authority.
  The existing audited retirement boundary now uses an allocation-free plan to
  contain each descriptor and header destructor and complete deallocation after
  a panic. This does not expand the audited module or its authority, and the
  central repair reduces its net unsafe-site inventory. Qualified descriptor
  slots own typed family and immutable binary-owner leases under three
  nonwrapping clocks. The private `0x87` resource record holds one exact
  `ResourceRef` Arc identity. Contained prepublication and terminal guards
  prevent a hostile final Drop from skipping typed rollback or deallocation,
  and relocation never invokes explicit close. MagicRef relies on the safe
  central `MagicPayload` firewall for a hostile final opaque-program
  destructor. Its move-only input and terminal plan add no second
  Magic-specific unwind or incident channel. The safe private owner covers
  Ordinary, NativeResource,
  frozen Writable, and Repacked storage without adding raw authority. No
  raw pointer, address integer, layout handle, draft, projection, or access
  authority escapes the module. The doc-hidden owner alone may move by value.
- Current gate and default: `term-heap-kernel-migration` compiles the inactive
  precursor. It rejects the legacy `unsafe-arena` and owning native ABI and has
  no `ProcessHeap`, collector, mailbox, facade, or public SDK constructor.
- Present owner and evidence: `dreamvm-term` owns the B5 module. Its sole
  canonical-foundation `unsafe impl Send` certifies only `RegionSetOwner`.
  Exhaustive compiler assertions close every admitted in-allocation record and
  direct storage word under `Send`; raw handles, drafts, projections, and access
  scopes remain thread-bound. Focused debug and release properties, fault
  matrices, exact layout checks, strict-provenance Miri, cross-thread move,
  relocation, collection, close, unwind, final term-domain lease ordering,
  canonical Fragment sharing, and persistent-root cohort tests exercise the
  selected representation directly.
- Selected owner or capability: ADR 0049 makes this B5 organization the sole
  64-bit production `RegionSetOwner`. The move-only owner is `Send + !Sync`;
  moving it preserves the allocation address and transfers its sole retirement
  authority. It admits no representation feature, selector, safe physical peer,
  shadow owner, or independently movable raw handle.
- Fresh evidence required: production still needs unrestricted valid-graph and
  deferred-family closure, collection, cross-owner transfer, complete
  binary-vheap policy, current-main density, allocator usable size,
  representative workloads, pinned-OTP differentials, and the complete
  heap-only Slice 5b cut. Attachment remains independent optional 5c work.
- Deletion or recertification condition: Slice 5b embeds the same selected
  owner directly, removes the migration-only dead-code posture, and proves the
  complete holder and collector boundary. It does not preserve a precursor or
  alternate representation beside production.
- Trust, multi-VM, and density risk: a structurally valid address is not live
  provenance. Partial initialization, stale owner, scope, or slot clocks,
  foreign domains, stopped relocation, allocation rounding, and simultaneous
  old and candidate allocations remain first-class evidence rows.
- Exact source evidence: ADR 0049,
  `crates/dreamvm-term/src/execution_word/region_set/storage.rs`, and the B5,
  Fragment, and PersistentRoot jobs in `.github/workflows/ci.yml`.

## Collection, process residency, and execution handoff

### U06: legacy unsafe-arena collector and heap adapter

Flags: `GATED`.

- Current operation and invariant: the Cheney collector follows raw `ConsPtr`
  cells, installs forwarding words, reconstructs `Term` from raw words, visits
  boxed interior slots, rewrites mutable roots, and reclaims dead payloads.
  `ProcessHeap::young_arena` and `install_arena` expose the term arena and TLS
  guard. Collection requires an exclusive heap, complete mutable roots, valid
  object layouts, and no unreported raw holder.
- Current gate and default: `dreamvm-gc/unsafe-arena` is off in the GC crate's
  direct default and enabled by the shipped higher-level arena feature.
- Present owner and evidence: `dreamvm-gc` owns collection and heap accounting;
  `dreamvm-term` owns raw layouts. ADR 0009 records the current feature posture,
  while the GC scope notes that the old arena still owes a complete measured
  production case.
- Selected future owner or capability: ADR 0041 selects one `RootInventory`,
  one safe algorithmic collector, and a representation-identical measured
  arena collector over `RegionSet`.
- Fresh evidence required: the safe backend must establish correctness first.
  The replacement unsafe backend then needs fresh ADR 0009 benchmark evidence,
  safe-versus-unsafe properties, forced movement, malformed-layout rejection,
  Miri or sanitizer coverage, root conservation, density, and pause bounds.
- Deletion or recertification condition: delete the old collector, old region
  slabs, and `Rootset<&mut Term>` integration after the new safe backend owns
  the production algorithm. Recertify only the new representation-identical
  arena kernel.
- Trust, multi-VM, and density risk: a missing root becomes UAF and an extra
  mutable alias invalidates forwarding. Regions and external leases are
  VM-owned; process populations at the 10k and 100k bands make root extent,
  metadata, and pause tails release gates.
- Exact source evidence: `crates/dreamvm-gc/src/lib.rs` (`collector` and
  `unsafe-arena` cfg), `crates/dreamvm-gc/src/collector.rs` (`evacuate`,
  `evacuate_word`, `drain_pending`, `cheney_collect_regions`, and
  `reclaim_dead`), `crates/dreamvm-gc/src/heap.rs` (`young_arena`, `install_arena`,
  `gc_minor_arena`, and `gc_major_arena`), and
  `crates/dreamvm-gc/Cargo.toml`.

### U07: process message homing into the receiver arena

Flags: `GATED`.

- Current operation and invariant: `Process::copy_message_home` obtains the
  receiver's unsafe young arena and deep-copies an incoming term. The receiver
  heap must be exclusively owned and parked, and every nested non-immediate
  value must be copied or retained under the correct home.
- Current gate and default: the production unsafe call is compiled under
  `dreamvm-process/unsafe-arena`; the process crate's direct default is off,
  while the shipped higher-level arena feature enables it.
- Present owner and evidence: `dreamvm-process` owns receiver homing and
  `dreamvm-gc` owns the arena capability. Existing mailbox and transfer tests
  certify the current `Term` copy route only.
- Selected future owner or capability: ADR 0041 as amended by ADR 0049 selects
  queue entries of exactly `Heap(ExecutionWord)` for Slice 5b, with a
  parked-receiver `TermBuilder` for copy-home. Slice 5c may later open
  `AttachedFragment(AttachedFragmentRoot)` after its independent evidence.
  Normal ingress belongs in the process and term companion inventories.
- Fresh evidence required: Slice 5b proves the receiver-park token, complete
  nested family copy, mailbox ordering, and fault behavior with no attachment
  arm. If Slice 5c selects attachment, it separately proves exact attachment
  release and retained Fragment density before opening that schema. Any new
  unsafe copy-home kernel joins the replacement arena's ADR 0009 packet;
  the 5b heap-only mailbox entry size remains required, as does the entry size
  of any selected 5c schema.
- Deletion or recertification condition: delete the direct `young_arena` call
  and current `Term` copy route. If a narrow unsafe builder adapter remains,
  recertify it under the receiver's exclusive build capability.
- Trust, multi-VM, and density risk: using the sender's region or wrong VM
  identity creates a stale pointer in the receiver. Cross-scheduler delivery
  and large mailbox populations expose attachment and copy amplification.
- Exact source evidence: `crates/dreamvm-process/src/process.rs`
  (`Process::copy_message_home`), `crates/dreamvm-process/src/lib.rs`
  (`unsafe-arena` cfg), and `crates/dreamvm-process/Cargo.toml`.

### U08: scheduler arena installation and trap-result homing

Flags: `GATED`.

- Current operation and invariant: scheduler run, root-inventory, process
  kernel, deferred, trap, and fiber paths install `ProcessHeap`'s arena in TLS;
  trap completion also copies values through `young_arena`. Every guard must
  drop before the resident yields, migrates, closes, or changes owner, and the
  process root set must remain complete for the entire installation.
- Current gate and default: these adapters are under
  `dreamvm-sched/unsafe-arena`. The scheduler crate's direct default is off;
  the shipped higher-level arena feature enables them.
- Present owner and evidence: `dreamvm-sched` owns execution sequencing,
  `dreamvm-gc` owns heap installation, and `dreamvm-term` owns TLS. Current
  slot, trap, fiber, and GC tests cover the legacy path.
- Selected future owner or capability: C1 selects the `RootInventory` adapter;
  C3 selects `RunLease` as the sole execution grant. An arena capability must
  be minted within that lease, never by ambient worker TLS alone.
- Fresh evidence required: the replacement arena packet from U06 plus exact
  terminal-path guard release, trap and fiber completion, migration refusal,
  cancellation, panic, and root-rewrite tests are required.
- Deletion or recertification condition: delete scattered `install_arena`
  calls and ambient TLS authority. If one narrow lease-scoped install adapter
  remains, its lifetime and non-migration proof must be recertified with the
  final resident layout.
- Trust, multi-VM, and density risk: a guard surviving handoff grants one
  worker access to another owner's heap. Worker-local TLS must not bind the
  wrong VM; installation overhead and resident metadata scale per dispatch.
- Exact source evidence: `crates/dreamvm-sched/src/run_loop/mod.rs`,
  `crates/dreamvm-sched/src/run_loop/drain.rs`,
  `crates/dreamvm-sched/src/root_inventory.rs`,
  `crates/dreamvm-sched/src/process_kernel.rs`, and
  `crates/dreamvm-sched/Cargo.toml` (all `install_arena`, `young_arena`, and
  `unsafe-arena` sites).

### U09: migration envelope unsafe `Send`

Flags: `UNGATED`.

- Current operation and invariant: `MigratableProcess` unsafely asserts `Send`
  for one move-only envelope containing a pid, a separately boxed lifecycle
  process, a separately boxed scheduler task, and the runnable bit. Packing is
  allowed only when the process is quiescent and has no live non-migratable or
  yielding BIF state; both records and their arena graph must move together.
- Current gate and default: the unsafe implementation is unconditional in
  `dreamvm-sched`; there is no per-crate feature gate.
- Present owner and evidence: `dreamvm-sched::migration` owns construction and
  unpacking. Scheduler migration tests and current field coupling are the
  production evidence. The safe, feature-gated `run_transfer_tournament`
  compares current split storage with the selected combined resident but has no
  production authority. Neither is a fresh ADR 0009 certification for C3.
- Selected future owner or capability: C3 selects one boxed process resident,
  a single owner grant, `DemandCell`, a move-only transfer packet, and
  `RunLease` quiescence. That packet is the one exact replacement owner.
- Fresh evidence required: C3 requires a fresh ADR 0009 resident-transfer
  decision before production unsafe adoption, plus Loom or equivalent
  ownership interleavings, fault injection at every handoff, duplicate-owner
  rejection, terminal-path cleanup, and representative local and migrated
  density and latency measurements.
- Deletion or recertification condition: delete this split-record envelope and
  its unsafe `Send` when the combined boxed resident packet lands. If the final
  packet still needs an unsafe auto-trait assertion, gate and certify that exact
  type rather than inheriting this implementation.
- Trust, multi-VM, and density risk: concurrent ownership is data-race and UAF
  territory. Destination VM, process domain, and generation must match before
  unpack; two separately allocated resident records waste density and cache
  locality.
- Exact source evidence: `crates/dreamvm-sched/src/migration.rs`
  (`MigratableProcess`, its unsafe `Send`, `new`, and `MigrationPayload`
  implementation), `crates/dreamvm-sched/src/run_loop/drain.rs`
  (`pack_and_route_migration` and `install_migration`),
  `crates/dreamvm-sched/src/run_transfer_tournament.rs` (`CurrentByValue`,
  `BoxedPointerLease`, `RunLease`, transfer guards, and terminal scenarios),
  `crates/dreamvm-resources/src/cross_sched.rs` (`MigrationPayload` and
  `CrossSchedSignal::Migrate`),
  `crates/dreamvm-sched/src/process_kernel.rs`, and
  `crates/dreamvm-sched/Cargo.toml` (`run-transfer-tournament`).

### U10: whole-runtime-owner unsafe `Send` assertions

Flags: `UNGATED`, `OWNER-OPEN`.

- Current operation and invariant: `ProcessKernel` and `Scheduler` each have an
  unconditional unsafe `Send`. Their soundness relies on moving the complete
  ownership graph between threads without concurrent access, including raw
  term-bearing pool state and process-table regions. Neither assertion grants
  `Sync`.
- Current gate and default: both implementations compile in the default
  `dreamvm-sched` build; no feature gate exists.
- Present owner and evidence: `dreamvm-sched` owns both types and documents
  whole-owner relocation. Existing scheduler and fiber tests cover current
  movement, but there is no isolated replacement packet.
- Selected future owner or capability: C3 selects resident ownership and
  `RunLease`, but current design does not yet say whether a whole scheduler or
  kernel must remain cross-thread movable after decomposition. C3 must map each
  surviving unsafe assertion to one exact final owner or delete it.
- Fresh evidence required: prove no interior worker alias survives relocation,
  all live fibers obey their pin, all resident grants are quiescent, and VM
  teardown drains external owners. If movement is part of the optimized
  resident transfer, it joins U09's fresh ADR 0009 packet.
- Deletion or recertification condition: revisit both implementations after
  the resident and scheduler environment split. Delete broad assertions where
  fields become independently owned; recertify only a final indivisible owner.
- Trust, multi-VM, and density risk: partial movement can leave raw state on the
  old thread or bind a scheduler to the wrong VM. Broad owners obscure which
  resident fields and queues account for per-process and per-worker memory.
- Exact source evidence: `crates/dreamvm-sched/src/process_kernel.rs`
  (`unsafe impl Send for ProcessKernel`), `crates/dreamvm-sched/src/beam.rs`
  (`unsafe impl Send for Scheduler` and its safety comment), and
  `crates/dreamvm-sched/Cargo.toml`.

### U11: pinned `FiberFuture` unsafe `Send`

Flags: `UNGATED`.

- Current operation and invariant: `FiberFuture` unsafely asserts `Send` so an
  unpolled future may enter scheduler-owned storage. After first poll, every
  poll and drop must occur on the same OS thread; a wrong-thread drop leaks the
  fiber instead of touching thread-affine coroutine state. The fiber body must
  hold no borrowed process heap.
- Current gate and default: the implementation is unconditional. The crate
  intentionally uses `deny`, not `forbid`, solely for this assertion; no
  feature disables it.
- Present owner and evidence: `dreamvm-fiber` owns the future and ADR 0033 owns
  its pin and drop contract. Scheduler predicates reject migration while a live
  fiber is attached.
- Selected future owner or capability: C3 retains the fiber as a pinned
  external owner beside, not inside, the generally movable resident lifecycle.
  `RunLease` and the transfer packet must refuse movement until it is absent.
- Fresh evidence required: recertify first-poll pinning, same-thread resume and
  drop, cancellation, panic, wrong-thread leak containment, and VM close against
  the final C3 resident. If C3 changes unsafe transfer rather than merely
  retaining the pin, it joins U09's fresh ADR 0009 packet.
- Deletion or recertification condition: retain only if the final resident has
  one explicit pin arm and teardown protocol; otherwise replace the unsafe
  assertion with a non-`Send` home-thread side owner.
- Trust, multi-VM, and density risk: native Rust fiber bodies may hold
  thread-affine state but are not a hostile sandbox. A wrong VM or worker can
  violate affinity; the configured coroutine stack and leak containment are
  material per-fiber density costs.
- Exact source evidence: `crates/dreamvm-fiber/src/lib.rs` (unsafe policy),
  `crates/dreamvm-fiber/src/future.rs` (`unsafe impl Send for FiberFuture` and
  poll/drop guards), `crates/dreamvm-fiber/Cargo.toml`, ADR 0033, and scheduler
  pin and owner checks in `crates/dreamvm-sched/src/process_kernel.rs`
  (`spawn_fiber` and `drive_fibers`),
  `crates/dreamvm-process/src/process.rs` (`Process::is_migratable`), and
  `crates/dreamvm-sched/src/run_loop/drain.rs` (`pack_and_route_migration` and
  `poll_fiber_trap`).

### U12: type-erased native fast-resume scheduler alias

Flags: `GATED`.

- Current operation and invariant: `FastResumeProbe` stores a type-erased raw
  scheduler pointer and reader callback. Scheduler readers dereference it to
  inspect disjoint pool, IO, and Rust-host fields while generated native code
  remains active. The scheduler must stay alive and pinned on the worker, and
  no overlapping mutable borrow may touch those exact fields.
- Current gate and default: the unsafe readers are under
  `dreamvm-sched/unsafe-jit`, which enables `dreamvm-interp/unsafe-jit`. Direct
  crate defaults are off; the shipped CLI default enables `unsafe-jit` under
  ADR 0024.
- Present owner and evidence: `dreamvm-interp` owns the inert probe carrier;
  `dreamvm-sched` owns installation and unsafe dereference. ADR 0024 and the
  current fast-resume tests certify only `LegacyOwningAbi12`.
- Selected future owner or capability: C3's `RunLease` must own exclusive
  resident execution, and C5's native activation must report quiescence through
  typed execution state. The selected direction deletes the broad raw alias in
  favor of a lease-scoped capability.
- Fresh evidence required: prove alias disjointness or eliminate it, then test
  runnable, IO, Rust-host, cancellation, generation-change, and close races.
  Any remaining raw fast-resume optimization needs fresh ADR 0009 generated-ABI
  evidence and sanitizer or equivalent coverage.
- Deletion or recertification condition: delete the raw `FastResumeProbe` data
  pointer and reader set when native state joins `RunLease`. If a typed
  projection remains, recertify its exact fields and lifetime.
- Trust, multi-VM, and density risk: a stale worker pointer or overlapping
  mutation is UB. The probe must never observe another VM; avoiding a per
  process atomic cannot justify an unaccounted broad alias.
- Exact source evidence: `crates/dreamvm-interp/src/lib.rs`
  (`FastResumeProbe`, install, and worker-local storage),
  `crates/dreamvm-sched/src/run_loop/mod.rs`
  (`fast_resume_scheduler_quiet_erased` and installation),
  `crates/dreamvm-sched/src/pool.rs` (`has_runnable_raw`),
  `crates/dreamvm-sched/src/io.rs`,
  `crates/dreamvm-sched/src/process_kernel.rs`, and the two crates' Cargo
  `unsafe-jit` features.

## Generated code, executable memory, and publication

### U13: JIT executable arena and raw entry invocation

Flags: `GATED`.

- Current operation and invariant: each `JitCompiler` reserves one contiguous
  Cranelift `ArenaMemoryProvider` for generated text. `CompiledFunction` stores
  a raw entry pointer; `build_native_target` transmutes it to `NativeEntry`,
  and `execute_jit` transmutes and calls the function. Code dumping also views
  finalized text through a raw slice. Text must be finalized, executable,
  immutable while called, ABI-compatible, and owned longer than every target.
  The built-in provider intentionally leaks finalized mappings on ordinary
  drop; only the consuming unsafe `JITModule::free_memory` operation reclaims
  them.
- Current gate and default: lowering and memory-provider construction compile
  in safe builds, while raw target construction, `Send`/`Sync`, dump reads, and
  invocation are under `dreamvm-jit-cranelift/unsafe-jit`. The direct crate
  default is off; the shipped CLI default is on for the current product only.
- Present owner and evidence: `dreamvm-jit-cranelift` owns compiler and arena
  lifetime. ADRs 0024 and 0042 name the sole current bridge
  `LegacyPerHookBindingV1` over `LegacyOwningAbi12`; their evidence does not
  certify a replacement memory owner.
- Selected future owner or capability: ADRs 0044 and 0050 select safe loading
  of one closed `ObjectModule` product into separate by-value text and material
  maps owned by the VM-local service's bounded store. The code server owns
  generation lifecycle and module/literal storage. The service owns the
  capability-keyed binding directory, while activations and continuations own
  exact `CodeBindingLease` values. The loader grants no invocation authority.
- Fresh evidence required: C4 needs nonzero power-of-two target-page and bounded
  section-alignment admission. Before the first copy or write of any kind, it
  validates each actual map base against target-page alignment and every
  checked `base + section_offset` address against its section alignment. C4
  also needs source-definition `code_size`, source-section extent, and
  mapping-relative text-map bounds for every relocation field, logical layout,
  page-rounded mapping, padding, protection, build-scratch, sharing,
  failure-terminal, real OS unload, and two-VM accounting. C5 needs fresh ADR
  0009 native
  boundary benchmarks, safe execution fallback, ABI and differential tests,
  sanitizer or equivalent checks, and forced reload, purge, and close races.
- Deletion or recertification condition: Slice 5b first deletes every legacy
  production admission and invocation route. At the later ADR 0050 switch,
  delete residual per-hook compiler arena, raw `CompiledFunction` address
  authority, address registry, and graveyard needed by the admitted narrow
  route. Recertify only entry invocation under an activation-owned binding
  lease and consumed production `RunLease`.
- Trust, multi-VM, and density risk: DREAM generates text from loader-validated
  IR; this is not permission to invoke arbitrary machine code. The current
  1 GiB virtual reservation per compiler or scheduler and duplicate text across
  VMs are explicit density and isolation risks.
- Exact source evidence: `crates/dreamvm-jit-cranelift/src/compiler.rs`
  (`CompiledFunction`, `build_native_target`, `JitCompiler::new_for_owner`,
  `JIT_ARENA_RESERVE_BYTES`, `execute_jit`, and code-dump raw slice),
  `crates/dreamvm-jit-cranelift/src/code_lifetime_tournament.rs`
  (`CURRENT_JIT_COMPILER_ARENA_VIRTUAL_RESERVE_BYTES`), and
  `crates/dreamvm-jit-cranelift/Cargo.toml` (`unsafe-jit`). The selected
  contract is the [native execution contract](native/native-execution-contract.md).

### U14: runtime contexts, materialization, raw binding registry, and dispatch

Flags: `GATED`.

- Current operation and invariant: `JitRuntimeCtx`, `JitCodeCtx`, and
  `MaterializationStore` retain helper, atom, module, literal, and operand
  addresses. A process-global binding registry keys `PublishedNativeTarget`
  owners by raw code address and reconstructs `Arc` ownership through raw
  operations. `DispatchSlot` publishes a raw `NativeTarget` through
  `AtomicPtr`. Every address must belong to the exact live runtime, code
  context, material batch, generation, and target owner observed by the call.
- Current gate and default: context containers and safe materialization exist
  without execution. Raw owner reconstruction and executable dispatch are
  under `dreamvm-jit-cranelift/unsafe-jit`, off directly and on in the shipped
  CLI default for the legacy product.
- Present owner and evidence: `dreamvm-jit-cranelift` owns contexts, binding
  groups, registry, and dispatch. Static artifact validation and ADR 0042's
  named legacy bridge certify only current hook-local publication.
- Selected future owner or capability: the code server owns the committed-
  generation capability, generation lifecycle, and exact module/literal owner.
  The VM-local service consumes that exact capability to mint one
  `BindingOpen` in its binding directory and publish a `CodeBinding` that
  leases literals and text. Active activations and suspended continuations own
  each `CodeBindingLease`. Raw addresses cannot mint publication authority.
- Fresh evidence required: validate complete-generation sealing, exact product
  equality, one-shot binding, duplicate and stale publication rejection,
  concurrent reload and purge, lease-delayed reclamation, two-VM isolation, and
  committed versus reserved memory. Any remaining unsafe raw publication joins
  C5's fresh ADR 0009 packet.
- Deletion or recertification condition: Slice 5b makes all generated routes
  incapable of publication. When the later narrow ADR 0050 product opens,
  delete the process-global `binding_registry`, raw handle minting, per-hook
  target context, and atomic pointer publication for that route. Recertify only
  the minimal interior pointer access under an activation-owned binding lease.
- Trust, multi-VM, and density risk: a valid entry paired with the wrong code
  context can be immediate UB. Process-global address maps can cross VM
  ownership, while per-binding materials, `Arc`s, caches, and duplicate code
  impose per-generation and per-scheduler density costs.
- Exact source evidence: `crates/dreamvm-jit-cranelift/src/context.rs`
  (`JitRuntimeCtx`, `JitCodeCtx`, `MaterializationStore`, binding groups,
  `binding_registry`, registration, and `registered_native_target`),
  `crates/dreamvm-jit-cranelift/src/dispatch.rs` (`DispatchSlot` and
  `AtomicPtr<NativeTarget>`), `crates/dreamvm-jit-cranelift/src/static_catalog.rs`,
  and `crates/dreamvm-jit-cranelift/Cargo.toml`.

### U15: generated frame, raw helper ABI, material slices, and exit decoding

Flags: `GATED`.

- Current operation and invariant: `JitFrame` carries raw service-table,
  register-bank, Y-stack, module, call, unwind, process, and material pointers,
  plus a permanently widened X bank. Generated helpers dereference those
  pointers, form raw operand and material slices, read and write `Term` words,
  cast process context, box exception pointers, and encode status for
  `execute_jit` to decode. Frame extents, aliasing, initialization, drops, and
  ABI layout must agree exactly between generated code and Rust helpers.
- Current gate and default: actual helper implementations, frame dereferences,
  and invocation are under `dreamvm-jit-cranelift/unsafe-jit`, off in the direct
  crate and on in the shipped CLI default for the legacy product.
- Present owner and evidence: `dreamvm-jit-cranelift` owns `JitFrame`, lowering,
  shims, and exit decoding. ADR 0024's benchmark and differential evidence is
  scoped to the current widened `Term` frame and legacy ABI.
- Selected future owner or capability: after C1 and completed C3, minimum C5
  selects a scheduler-local execution bank, compact spill storage,
  `ExecutionState`, `StatepointDescriptor`, typed exits, `RootInventory`,
  consumed production `RunLease`, and an activation-owned `CodeBindingLease`.
  ADR 0050 closes the initially default-off product and service admission.
- Fresh evidence required: fresh ADR 0009 generated-ABI measurements,
  layout assertions, arbitrary-input helper tests, safe-versus-native
  differential tests, forced GC and movement, typed exit coverage, mutation and
  lifetime rejection, and sanitizer or equivalent runs are required.
- Deletion or recertification condition: Slice 5b removes legacy frame
  admission. Delete permanent X-bank widening, broad root extent, untyped
  integer status, unowned material pointers, and machine-stack values across
  statepoints when the later narrow product replaces their admitted route.
  Recertify the exact closed product, not individual helpers in isolation.
- Trust, multi-VM, and density risk: the runtime creates the frame and generated
  code from validated IR, but every length and context is still a dereference
  precondition. Module, BIF, process, and binding contexts must belong to one
  VM. Widened banks and per-activation scratch are direct resident costs.
- Exact source evidence: `crates/dreamvm-jit-cranelift/src/frame.rs`
  (`JitFrame`), `crates/dreamvm-jit-cranelift/src/shims.rs` (`x_read`,
  `x_write`, `y_read`, `y_write`, `decode_operand`, raw slice construction,
  process-context access, exception materialization, and
  `take_frame_exception`), and
  `crates/dreamvm-jit-cranelift/src/compiler.rs` (`execute_jit` frame assembly
  and exit decoding).

### U16: generated static AOT externs and material references

Flags: `UNGATED`, `GATED` at invocation.

- Current operation and invariant: the CLI emits Rust containing an unsafe
  extern block for AOT entry symbols and unsafe references to generated static
  material. The catalog must pair each entry with its exact manifest, product,
  material, generation, and VM binding before invocation. The generated source
  itself has no per-crate unsafe feature cfg; invocation remains behind the JIT
  consumer gate.
- Current gate and default: catalog generation is ordinary CLI functionality
  and emits ungated unsafe source. `dreamvm-native-code` remains safe and inert.
  `dreamvm-jit-cranelift/unsafe-jit` gates target reconstruction and invocation,
  and is default-on only in the shipped CLI's legacy product.
- Present owner and evidence: `dreamvm-cli` owns source generation,
  `dreamvm-native-code` owns safe registration validation, and
  `dreamvm-jit-cranelift::static_catalog` owns binding and materialization.
  ADRs 0038, 0024, and 0042 scope current evidence to the legacy bridge.
- Selected future owner or capability: the code server owns the exact committed-
  generation capability and module/literal owner. The VM-local service owns
  key-v2 artifact storage and the binding directory, mints `BindingOpen` only
  from that capability, and publishes a binding that leases literals and text.
  AOT later uses the same ADR 0050 product and statepoint contract as JIT.
- Linked process-image text is not an independently owned `TextArtifact` under
  ADR 0044. Slice 5b makes its legacy route incapable of publication. It may
  execute later only after gaining conforming backing and entering the same
  VM-local service and narrow default-off product as JIT.
- Fresh evidence required: prove emitted-source lint posture, symbol and
  manifest equality, duplicate and malformed rejection before publication,
  linker and object-format behavior, exact materials, reload and close, two-VM
  binding, and the C5 fresh ADR 0009 generated-ABI packet.
- Deletion or recertification condition: delete legacy generated catalogs and
  raw symbol linkage as publication authority, or put the final generated
  unsafe module behind the exact selected product and recertify its extern and
  static lifetime contracts.
- Trust, multi-VM, and density risk: linked artifacts are build outputs, not a
  hostile dynamic-code boundary, but malformed metadata must fail at startup
  before pointer publication. A process-global catalog must bind distinct
  contexts per VM; copied materials add per-binding memory.
- Exact source evidence: `crates/dreamvm-cli/src/build_cmd.rs`
  (`generate_static_artifact_catalog`, emitted `unsafe extern` block, and
  emitted static material reference),
  `crates/dreamvm-native-code/src/registration.rs`,
  `crates/dreamvm-jit-cranelift/src/static_catalog.rs`, and the CLI and JIT
  Cargo `unsafe-jit` feature wiring.

### U17: backend-neutral native entry and context vocabulary

Flags: `INERT`.

- Current operation and invariant: `dreamvm-native-code` defines
  `NativeEntry` as an unsafe extern function type and stores opaque code-context
  pointers in `NativeTarget`. The crate validates and carries these values but
  neither dereferences the context nor invokes the entry.
- Current gate and default: the crate forbids unsafe code and needs no local
  unsafe feature because it performs no unsafe operation. The consuming JIT
  invocation is gated as recorded in U13 through U16.
- Present owner and evidence: `dreamvm-native-code` owns the ABI vocabulary,
  manifests, product identity, and registration validation. The current product
  is `LegacyOwningAbi12`; type declarations alone certify no execution path.
- Selected safe continuation: ADR 0044 assigns this crate only value-level
  artifact identity, checked-offset ledger, relocation closure, and typed
  platform-unwind disposition. Its concrete safe object loader and by-value
  maps remain private to the JIT adapter but need no unsafe feature. A future
  registration guard, raw pointer derivation, and invocation remain separately
  gated. A safe ledger cannot certify bytes it does not own.
- Selected future owner or capability: `dreamvm-native-code` keeps value-level
  product identity. The code server owns generation lifecycle and each exact
  module/literal owner, the service owns bindings and text, and activations or
  continuations own binding leases. ADR 0050 selects the later entry signature,
  execution frame, provider tuple, statepoint relation, and typed exits after
  C1, completed C3, and minimum C5.
- Fresh evidence required: no ADR 0009 result is inherited from an inert type.
  The consuming C5 boundary needs its own ABI layout, behavior, performance,
  lifetime, and invalid-product evidence before activation.
- Deletion or recertification condition: Slice 5b retires
  `LegacyOwningAbi12` as an executable product before a successor lands. It may
  remain only as stale-artifact rejection vocabulary until the later narrow
  product opens and that rejection window closes.
- Trust, multi-VM, and density risk: an opaque pointer is harmless until a
  consumer invokes it; that consumer must bind entry and context to the same VM
  generation. ABI vocabulary must not grow permanent resident fields merely to
  accommodate one backend.
- Exact source evidence: `crates/dreamvm-native-code/src/lib.rs`
  (`forbid(unsafe_code)` posture), `crates/dreamvm-native-code/src/abi.rs`
  (`NativeEntry`, `NativeFrame`, `CodeCtx`, and `NativeTarget`), and
  `crates/dreamvm-native-code/src/registration.rs`.

## Statepoints and moving roots

### U18: planned statepoint root publication and pointer rewrite

Flags: `PLANNED`, `FEATURE-OPEN`.

- Current operation and invariant: `dreamvm-native-statepoint` currently
  validates safe schema and compiler liveness facts. It has no production
  consumer, dereference, root publication, collection, materialization, or
  reload path. Therefore no current native statepoint rewrites a pointer; native
  execution returns to the legacy slot boundary before ordinary root handling.
- Current gate and default: the crate forbids unsafe code and has no unsafe
  feature. No final native execution or statepoint feature has been selected.
- Present owner and evidence: `dreamvm-native-statepoint` owns rejection-only
  descriptors and liveness certificates. Its crate scope and the
  [native statepoint kernel](native/native-statepoint-kernel.md) explicitly
  deny production authority to the current proof backend.
- Selected future owner or capability: C5 selects
  `StatepointDescriptor` plus mutable `ExecutionState`; scheduler `RunLease`
  publishes dynamic roots into GC `RootInventory`, the moving collector rewrites
  every published word, and native execution reloads before resuming. Exact
  schema ownership is selected across native-statepoint, scheduler, and GC;
  the final product and feature remain open for a later ADR.
- Fresh evidence required: reject missing, duplicate, stale, and mutated facts;
  force minor, major, and full movement at every statepoint; prove complete root
  publication and reload; compare full interpreter-visible state; cover
  arbitrary inputs, binding lease and close races, compact-spill density, and
  fresh ADR 0009 evidence for any generated unsafe implementation.
- Deletion or recertification condition: keep the current crate
  non-production until C5 closes the exact product. Delete placeholder or
  backend-only facts that cannot bind to the selected descriptor; recertify the
  entire publication, rewrite, and reload chain as one boundary.
- Trust, multi-VM, and density risk: compiler facts are untrusted until schema,
  product, generation, and instruction position validate. A missing root is
  UAF after movement; a root from another VM corrupts ownership. Root and spill
  extent must be compact and accounted per activation.
- Exact source evidence: `crates/dreamvm-native-statepoint/src/lib.rs`
  (safe posture and schema), `crates/dreamvm-native-statepoint/src/liveness.rs`
  (certificate and rejection rules),
  `docs/crates/dreamvm-native-statepoint.md`, the native statepoint design, and
  C5 in the runtime ceiling-removal plan.

## Closure rule

Every record must end in one of two states before its consuming checkpoint can
close:

- deleted, with source and feature paths absent; or
- recertified under one exact owner and capability, with the final feature
  posture, safe comparator where ADR 0009 applies, fresh proof and benchmark
  packet, hostile-input rejection point, VM-isolation proof, and density costs
  recorded beside the implementation.

An unsafe operation with no feature gate cannot be grandfathered into the
replacement. An `OWNER-OPEN` or `FEATURE-OPEN` record cannot authorize code;
the named checkpoint or later ADR must close it first.
