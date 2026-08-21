# dreamvm-gc

Layer: 6 (see `crates/xtask/src/main.rs::layer_map`)

ADR 0049 amends the future C1 heap cutover in this scope. Slice 5b directly
installs the sole B5 owner and a heap-only resident mailbox, preserves all five
binary-vheap policy words and their introspection, and admits every valid BEAM
graph through migrated and durable boundaries. The same cut closes every
reachable runtime holder through `ExecutionWord`, canonical Fragment, or an
exact named owner; no generic `OffHeapTerm`, owning-`Term` carrier, conversion,
or holder migration remains for C2. Owner generation, scope epoch, and
nonwrapping `DescriptorSlotGeneration` qualify every cold 5b descriptor payload
and reference. Attachment remains an unselected 5c schema opening, and C2 is
policy optimization only. Existing descriptions of current
production collectors remain current; conflicting future default-flip,
dormant-arm, durable-holder deferral, or rejection language does not.

## Purpose

`dreamvm-gc` owns the per-process heap, generational collection policy, mutable
root contract, resource cleanup hook, and GC accounting. Collection is
synchronous for one process; it does not stop sibling processes or scheduler
threads. The crate performs no I/O and has no async runtime dependency.

## Ownership and roots

Each process owns one `ProcessHeap`. Only the scheduler thread running that
process may allocate into or collect it. A raw `Term` backed by the process heap
must not enter shared state or a cross-thread queue. Copy it into the destination
process or detach it into an `OffHeapTerm` first.

Runtime collection receives a `Rootset<'_>` of mutable `Term` slots. The arena
collector relocates cons cells and rewrites roots and interior pointers in
place, so copied root values are insufficient. The scheduler gathers all
heap-bearing process state, including:

- X registers and the Y stack;
- dictionary keys and values;
- mailbox messages;
- caught stacktrace and active exception terms;
- parked continuations and pending runtime terms;
- distribution terms retained across a slot boundary.

Identity-only fields such as parent pid and group leader contain no process-heap
pointers. The scheduler examines the full allocated X and Y storage. It omits
immediate words from the mutable `Rootset` because integers, atoms, nil, and the
internal non-value sentinel cannot contain process-heap pointers or require
rewriting. Every cons and boxed slot remains rooted. Reducing the examined
storage requires an exact liveness source; guessing from a resume instruction
has caused omitted roots and use-after-free.

Root completeness and exclusive process access are safety invariants, not a
sandbox. DREAM trusts validated bytecode and complete runtime bookkeeping.
Hostile workloads require a separate process or OS boundary.

## Selected migration contract

The current `ProcessHeap` and `Rootset<'_>` of mutable `Term` slots remain
production behavior until the feature-gated vertical lands.
[ADR 0041](../decisions/0041-separate-execution-words-from-term-ownership.md)
assigns this crate the collection-policy and exclusive-mutation side of
`region-set-v1` and the collector side of `root-inventory-adapter-v1`.
`dreamvm-term` owns the backend-neutral `RegionSetOwner` storage and projection
core,
so lower-layer native borrowing does not depend upward on this crate.

In that contract, every process heap field and mutable root is the same private
eight-byte `ExecutionWord`. The word is `Copy`, has no drop glue, owns no graph,
and is inert `Send + Sync` storage. `ObjectStorageWord` has the same inert
auto-trait law. Neither word grants projection, provenance, lifetime, root, or
mutation authority. `ProcessHeap` contains exactly one term-owned
`RegionSetOwner` and owns generational allocation and collection policy. C1
slice 5b atomically replaces the safe young and old vectors, old `HeapRegions`,
and the zero-sized witness with that owner. It never adds a sidecar. Each
occupied cold descriptor slot contains one complete qualified payload before a
reference can name it.

Direct projection derives provenance from fixed process-space authority and
checks range, alignment, exact object start, and boxed-or-cons shape in
owner-local O(1) work. It performs zero attachment-page or VM-domain work and
no lookup, lock, reference count, allocation, atomic operation, counter update,
or observation. External projection checks the one-based slot, owner
generation, scope epoch, `DescriptorSlotGeneration`, qualified payload kind,
segment bound, object start, and shape. The three clocks are separate, nonzero,
and nonwrapping. In 5b exclusive owner or collection authority installs the
complete payload while unreachable and assigns or advances its slot generation
before a qualified reference exists. The reference carries no receipt or
ownership. `RegionAttachment`, publication guards, attachment occupancy, attachment
generations, and attachment-specific ownership remain unselected 5c concerns
with no implementation. Direct projection never enters cold descriptor or later
attachment state.

The safe backend and every later arena backend implement that identical
validation law. Object-start indexes, block directories, bitmaps, and other
physical metadata are reversible collector choices. Their capacity, retained
bytes, lookup work, and locality are measured before the default flip; none is
part of the execution-word or public projection ABI.

RegionSet descriptors use lazy paged cold storage beside fixed hot process
spaces. Any attachment storage remains a separate 5c selection.
`RegionSetOwner` never lives in `ProcessRareState`, a
scheduler table, or a PID table. A lazy move-stable owner before C3 and an
inline owner after C3 remain private measured placements. Descriptor retirement
and reuse in 5b require a major or explicit full trace of every root, reachable
interior, descriptor child, and native-statepoint class, with stale
`DescriptorSlotGeneration` rejection. Attachment retirement and reuse remain
closed until 5c additionally proves attached handles, manifests, typed
quiescence, receiver-exit cleanup, and fresh current-main density. Only
afterward may it select and open public and inbox zero-copy attachment.

The scheduler's typed `RootInventory` remains the only root classification.
Its versioned adapter consumes one lifecycle scope with a non-cloneable
exclusive execution/collection authority for the exact process and heap epoch,
verifies exact category counts, and yields each mutable execution-word slot
once. V1a mints that `!Send + !Sync` authority only from the current scheduler's
already-exclusive mutable task/process collection boundary. The RegionSet
storage owner is `Send + !Sync`, but cannot be inspected or mutated without
that authority. C3 later makes the non-cloneable `!Send + !Sync` production
`RunLease` its sole mint and deletes the compatibility path without changing
the adapter. A later resident transfer must consume quiescence, publish every
root, end the lease, and remove or pin thread-affine attachments before it
yields a safe-by-type `Send` core. This is a dependency on C3, not a claim that
C3 integration exists here. The current `LegacyRootsetAdapter` is deleted
rather than retained as a second owning-root path.

Slice 5a now supplies both the representation-neutral seal and its
migration-only owner-bound `ExecutionWord` instantiation while preserving
production holders. The generic seal fills one exact category-major
allocation and rejects any unfilled reservation. A fresh invariant scheduler
grant retains the exclusive process, task, and heap split; the paired
`RegionRootAdmission` exclusively borrows the exact RegionSet owner and
shallow-validates each word's domain, owner generation, lexical scope epoch,
and exact immediate, direct, or external starting locus. Scan admission does
not advance `TermScopeEpoch`, mutate a word, project fields, or establish a
complete trace.

The one-shot verified V1 inventory cannot escape its HRTB callback, cross a
thread, or yield quiescence, retirement, or reuse authority. Production still
hands the same verified `Term` allocation to `Rootset` without a second slot
list or slot-reference copy. The ordinary `Rootset::push` and `extend` APIs
remain for existing callers, and `LegacyRootsetAdapter` remains the sole
production consumer until Slice 5b atomically replaces `ProcessHeap` and every
holder.

Minor, major, full, hibernate, poison, and later native-statepoint paths use
that same adapter. Version 1 fixes `RootCategory::NativeStatepoint` as
`Zero(NativeStatepointRootAuthority) | Dynamic(ExecutionWord slots)`. V1a can
construct only `Zero` and rejects `Dynamic`; the post-term native slice opens
the dynamic form under the production `RunLease`.

Slice 5b changes `ProcessHeap`, roots, all arbitrary-term interpreter and
process holders, list and tuple storage, the resident mailbox schema, and the
minimum Fragment build, seal, transfer, and heap-copy installation path
atomically. Runtime and public installation cannot mint or use
`AttachedFragment` there. Pre-publication candidates retain their consuming
failure terminals. Slice 5b supplies the complete major or explicit full trace
needed for descriptor retirement and reuse, and V1a completes at the end of
5b. If 5c selects attachment, it extends that trace with typed quiescence,
receiver-exit cleanup, attachment retirement and reuse, and density evidence
before opening public and inbox zero-copy attachment. Every other family is
reached only through an owner-level descriptor. Resident descriptors expose
`ResidentChildren` execution-word slots to the collector; immutable Fragment
and literal descriptors use `ImmutableChildren`, contain no execution words,
and are never rewritten during process collection. The old arena and all
generated native execution fail closed in that build. The safe object-block
backend establishes the production word and owner law first; a later fresh ADR
0009 packet may replace allocation and collection mechanics behind
`unsafe-arena` without changing the word, roots, Fragment, manifest, or public
Rust boundary.

The [term migration design](../design/term/term-heap-kernel-migration.md) owns
the complete contract and evidence. The
[holder and detachment inventory](../design/term/execution-word-holder-inventory.md)
owns conversion and deletion prerequisites. No production word constructor
lands while those documents or the `dreamvm-term` scope disagree.

## Collector configurations

### Arena collector

The `unsafe-arena` feature enables the runtime collector used by the `dreamvm`
facade and CLI. Cons cells allocate in process-owned bump regions. A minor
collection evacuates reachable young cells into existing old space and rewrites
old-to-young edges. A major collection evacuates both generations into fresh
young space and discards old space. Forwarding marks preserve sharing and
cycles. Boxed payloads stay at stable addresses while their interior term slots
are traced.

The audited unsafe code is confined to the arena and collection boundary. ADR
0009 defines the feature-gate requirements, and ADR 0013 defines the tagged-word
and pointer-provenance rules. `Cargo.toml` carries `unsafe_code = "deny"`
because Cargo cannot make a `[lints]` entry conditional on a feature; the crate
root tightens that to `forbid` under
`#![cfg_attr(not(feature = "unsafe-arena"), forbid(unsafe_code))]`, so a build
without the feature cannot contain unsafe code at all.

`benches/gc_pause.rs` measures the snapshot collector in every configuration:
`gc_minor` and `gc_major` are the value-slice convenience entry points and route
to the snapshot core regardless of the feature, so rebuilding them with
`--features unsafe-arena` does not compare the two collectors. The arena path
still owes ADR 0009 section 5 its measured improvement, on a workload of boxed
and compound terms.

### Snapshot collector

Without `unsafe-arena`, the heap stores top-level `Term` snapshots in vectors.
This safe implementation supports focused tests and feature-matrix builds. A
safe-mode `Term` clone owns independent storage, so the collector treats each
root occurrence as one allocation claim: one root retains at most one `=:=`
snapshot candidate. Equal unrooted candidates are collected independently,
including resource terms, instead of surviving merely because their value
matches a root.

This is an occurrence-preserving, non-relocating model rather than the
production runtime collector. It does not expose or infer tagged-pointer
identity, and it does not replace the arena collector's tracing and root
rewriting contract.

Because it has no physical region, the snapshot heap denominates occupancy in
stored values where the arena and C BEAM count heap words, and messages never
enter its heap accounting (the delivery residency marker is forced off, so
every message stays a rooted owned value regardless of `message_queue_data`).
Word-denominated observables therefore diverge on this configuration: a
`max_heap_size` limit is compared against value counts plus a structural
mailbox walk, and the `large_heap` system-monitor threshold (which OTP clamps
to a 16384-word minimum) is out of scale with value counts and cannot fire on
realistic workloads. The shipped `dreamvm` runtime selects the arena, where
these observables match C BEAM; the divergence is registered in
`docs/reference/otp-parity-gaps.md` and pinned by per-configuration
expectations in the scheduler's kernel tests.

Word denomination has been implemented and measured, and it does not land in
this crate alone. A word ledger per generation, maintained where the
generations are mutated and fed by the `heap_word_size` both collectors already
compute per survivor, is enough to make the observables word-shaped, and it
makes the snapshot collector substantially faster because its trigger stops
comparing a value count against a word limit. It also changes the input to two
calibrations that live elsewhere: the scheduler's `max_heap_size` kill path
adds a structural inbox walk as its surrogate for OTP's prospective heap block,
which double-charges the mailbox once heap words include messages, and the
pinned OTP alloc-pressure cadence differential shifts by one minor collection.
Closing the register row is a coordinated change across this crate, that kill
path and cadence calibration, and the `dreamvm-process` residency marker.

Separately, and not fixable by any accounting change here: a clone on this arm
materialises an independent copy rather than sharing, so the heap genuinely
holds one copy per reference where the arena and C BEAM hold one. This crate
cannot observe the difference, because term identity is private to
`dreamvm-term`.

The temporary `term-heap-kernel-migration` feature uses this safe backend and
adds one private, zero-sized heap-authority witness to `ProcessHeap`. It adds no
attachment table or eager per-process allocation. It is a composition proof,
not a selected sidecar layout. Cargo rejects selecting it
with `unsafe-arena`, and focused 64-bit layout guards retain the existing
112-byte `ProcessHeap` and 824-byte process hot-record baselines. Five binary
virtual-heap policy words account for the 40-byte increase from the historical
pre-vheap controls. The authority proof separately pins its witness at zero
bytes with alignment one, so a future baseline change cannot masquerade as
witness overhead. See the
[build-authority packet](../perf/experiments/term-heap-kernel-build-authority.md).
Its doc-hidden callback creates a fresh invariant `FamilyMigrationScope` brand
while mutably borrowing that witness. Move-only process and detached legacy
owners cannot escape the callback or enter another heap's scope. Process HAMTs
are rejected without consumption and only enter through an `OffHeapTerm`;
ordinary containers expose every rewritable child slot. Future manifest kinds
are classification evidence only and add no eager table. See the
[family-bridge packet](../perf/experiments/term-heap-family-bridge.md).
These owning wrappers do not satisfy ADR 0041's production bridge. V0 replaces
them with owner-level descriptors retained by a real `RegionSetOwner` or
manifest; an owning value never becomes a process or Fragment payload word.

The same migration feature compiles a test-only safe backend for the selected
private 64-bit `ExecutionWord`. Stable boxed word slices stand in for future
process and external owners. A higher-ranked process callback mints the only
direct projection scope, validates heap identity, generation, extent, object
start, and shape, then derives the candidate from the live allocation base with
strict-provenance `with_addr`. External resolution requires an owner-minted
table ticket containing the table identity, surrogate table generation, and
one global replacement epoch. It rejects stale table generation or global
epoch before probing a slot. Its completion calls model caller-supplied
complete root, manifest, and mutable-interior scan premises before reuse. They
are not yet coupled to the runtime `RootInventory`, so the backend proves the
conditional reuse algorithm and is not production authority. Safe process-block
generation and global replacement-epoch exhaustion are terminal in this V0
proof. Independent RegionSet owner generation, scope epoch, and slot attachment
generation were the historical vocabulary. Production `region-set-v1`
requires owner generation, scope epoch, and neutral
`DescriptorSlotGeneration` stale and exhaustion validation instead. Checked
local counters prove a direct projection does
one direct-owner probe and zero external-table probes; counter overflow is a
typed failure rather than a saturated observation. This backend does not
change `ProcessHeap`, the current collector, or any production term path. Its
explicit proof facade is the only mint and raw-classification seam; no
production holder accepts the word until the whole V1a holder slice and root
adapter are ready. See the
[word proof packet](../perf/experiments/term-heap-word-proof.md).

The slice-taking `gc_minor`, `gc_major`, and `hibernate` methods operate on the
snapshot model. Runtime code uses the corresponding `*_roots` methods.

### Migration collector evidence

The term crate's feature-gated
[collector and public-root tournament](../perf/experiments/term-collector-root-tournament.md)
compares one generational moving design with two root authorities against
hybrid and fully safe nonmoving controls. It exercises a required remembered
old-to-young edge, root rewriting, stable structural borrowing, page holes,
literal generations, and fragment slack. Its follow-on repeats minor
collection through explicit promotion ages and remembered-edge densities, then
performs actual allocation and hole reuse after multi-page sweep at several
live densities. It also compile-fails invalid public root and freeze authority
and reuses the RA-2 fragment lifecycle for a nested multi-root call result
whose roots share one call-result lifetime.
That tournament established the bounded tradeoffs used by the selected
[term and heap migration contract](../design/term/term-heap-kernel-migration.md).
The contract now carries the moving hybrid plus process-local freeze direction
into the production vertical and retains the safe nonmoving design as its
algorithmic control. This is not a production default flip. The vertical can
reopen the direction under its documented density, pause, or borrow stop
conditions.

The maintainer-only `term-major-density-packet` feature depends on
`term-heap-kernel-migration` and exposes one doc-hidden module for its example
consumer. It runs repeated safe major collections over the selected migration
word, comparing moving freeze and call-fragment authority with stable
nonmoving borrowing under identical application demand. It reports exact work,
concrete block and side-metadata capacity, simultaneous protocol phases,
post-shrink storage, and checked 10K and 100K density envelopes. It explicitly
does not report allocator headers, RSS, cache or TLB cost, or timed pause
tails. The packet changes neither `ProcessHeap`, production collection policy,
nor the `Rootset` contract. See the
[major collection and density envelope](../perf/experiments/term-major-density-envelope.md).

## Collection and sizing

A minor collection promotes live young data to old space. It escalates to a
major collection when old space is full or `max_minor_gcs` has been reached.
`minor_escalates_to_major` is that condition as a standalone predicate: the
minor entry points apply it as their first act, and a caller that must name the
collection kind before the sweep starts — the scheduler choosing between
`gc_minor_start` and `gc_major_start` for the trace stream — reads the same
predicate, so the two cannot disagree. A major collection places all survivors
in fresh young space, frees old space, and resets the minor counter. Hibernate
uses the major path, runs resource cleanup, and then shrinks young space to
`max(INITIAL_HEAP_SIZE, live + 1)`.
For the arena collector, `live` is physical BEAM-word occupancy rather than
the number of cons cells.

The size policy follows the pinned 64-bit OTP reference:

- `INITIAL_HEAP_SIZE` is 233 words;
- `heap_sizes_slice()` returns OTP's 137-entry growth table;
- `DEFAULT_MAX_MINOR_GCS` is `u16::MAX`;
- `BIN_VH_MIN_SIZE` is 46,422 words;
- `next_bin_vheap_size` applies the OTP floor and table rounding;
- a new or fully swept heap has no old-generation allocation.

A second budget covers off-heap binary payload. A refcounted binary occupies a
fixed handful of heap words no matter how many bytes it retains, so the heap
limit alone cannot notice a process holding megabytes of binary. Each generation
therefore also accumulates the retained payload in BEAM words, matching OTP's
`orig_size / sizeof(Eterm)` rule and OTP's on-heap threshold. `bin_vheap` covers
the young generation and `bin_old_vheap` the promoted one. Passing the young
limit makes a collection desired at the next slot boundary; reaching the
promoted limit escalates the next minor to a major, because only a full sweep
releases promoted payload. Both limits are floored at `min_bin_vheap_size`,
but the floor and live limits have distinct update authority. Spawn and spawn
options initialize the rounded floor and both limits together. A runtime
`process_flag/2` changes only the floor; the current limits remain observable
until their owning collection transition. `system_flag/2` replaces the
VM-local floor with the heap-table ceiling of its request, so it may lower the
boot default as well as raise it. Young pressure is strict `usage > limit`,
while old pressure escalates at equality. A minor resets young usage, adds
survivors to old usage, resizes only the young limit, and leaves the old limit
unchanged. A full sweep resets old usage, resizes the old limit from pre-sweep
young overhead, and resizes young from its survivors. These transitions follow
OTP 29.0.5 `bif.c::process_flag_2`, `bif.c::system_flag_2`,
`erl_process.c` process initialization, and `erl_gc.c::sweep_off_heap` plus
`do_next_vheap_size`.

The snapshot collector charges whole values as they are allocated; the arena
classifies each box at its allocation point and carries the figure in the
region's allocation ledger, so promotion and reclamation move it for free.
Those legacy holders express exact usage only for alias-free refcounted-binary
graphs: they have shared payload identity but no separate owner-local BinRef
identity. The private B5 precursor in `dreamvm-term` now distinguishes one
qualified lease from its shared payload and scans it once, but no production
`ProcessHeap` consumes that report yet. Exact alias accounting, cross-owner
lease minting, Fragment and message transfer, and native-resource destination
lease adoption remain 5b dependencies. `process_info(Pid,
garbage_collection_info)` reports both generations and both live limits.

Limits are logical collection thresholds rather than Rust allocation
capacities. The arena uses BEAM heap words throughout: two words per cons cell
plus each process-owned box's shallow footprint. Nested allocations register
separately, so a parent box does not count its children twice. Off-heap and
literal boxes do not consume a process generation's budget.

The scheduler installs a process's current young occupancy, logical BEAM-stack
words, and limit on context-in, then clears them on context-out. DREAM keeps the
Y stack in separate Rust storage, but capacity checks still charge its slots,
one saved continuation word per Allocate frame, and OTP's one-word heap/stack
guard against the same logical block. The counter changes only at frame
boundaries; term allocation reads it in O(1). The arena collector seeds heap
occupancy from physical words, while the snapshot collector seeds it from its
reference heap. A combined request that ends exactly at the limit fits.
Crossing the limit requests an early yield so collection can run at the slot
boundary. The check cannot interrupt one Rust BIF while it builds a large
result.

`request_young_capacity` is the instruction-boundary half of that contract.
`Allocate`, `AllocateHeap`, and `TestHeap` call it before advancing. A shortfall
records the combined reservation and yields at the unchanged instruction; an
Allocate frame has not opened yet. The scheduler owns the complete mutable root
set. After collection, `ensure_young_capacity` grows the logical block to fit
the remaining live heap, current or requested stack, guard, and requested heap
words, then dispatch retries the instruction.
The pinned OTP heap-size table drives growth, and exact table entries remain
unchanged. A
reservation on a fresh empty heap uses the full-sweep resize path, so it does
not invent an old generation or increment `minor_gcs`. The prospective young
heap block also participates in `max_heap_size` enforcement before construction;
a large reservation cannot defer the limit check until after it has allocated.

### Collection cost is a resilience property

A collection is a plain Rust loop. It charges no reductions, contains no yield
point, and holds its scheduler thread until it returns, so everything that
depends on that thread advancing is delayed by exactly the collection's wall
time: `receive after`, `erlang:send_after/3`, a supervisor's shutdown timeout,
and a test framework's timetrap alike. Collection cost is therefore closer to a
correctness property than to a performance one, and any term of it worse than
linear in the live set is a resilience defect rather than a slow path. A process
retaining tens of millions of cons cells once held a scheduler thread for
minutes per collection, which no timer could interrupt.

The generational from-space test is where that bites hardest, because it runs
once per cons word the scan touches and so multiplies the whole live set. It
binary-searches the sorted slab ranges for that reason;
`one_collection_does_not_walk_every_slab_per_cons_word` bounds it, and
`reclaim_dead` avoids the same shape by walking cells slab-sequentially rather
than by index.

One remaining cost is linear and currently unbudgeted: a minor collection has no
remembered set, so it finds old-to-young edges by tracing the whole reachable old
generation in place rather than by consulting recorded edges. A minor collection
therefore costs O(live set) where the pinned OTP's costs O(young). Measured, a
fixed amount of fresh allocation grows from 62 ms to 1.3 s as a separately
retained structure grows from ten thousand to a million cons cells, where OTP
stays flat at 22 ms. The write barrier and remembered set that would close it are
specified in
[the term migration design](../design/term/term-heap-kernel-migration.md); until
they land, a workload that retains a large live set and keeps allocating pays for
the retained set on every collection.

## Arena boundary

`ProcessHeap::install_arena` is the feature-gated scheduler context-in seam. It
is explicitly unsafe and returns a guard that restores the prior thread-local
arena on drop, including during unwinding. The scheduler holds that guard
through dispatch and slot-boundary collection, then drops it before any exit or
migration path can reclaim the process heap. Collection replaces the value in
the move-stable young-region field; it does not install or clear thread-local
state independently. Arena and allocation-pressure state are one nested RAII
context: context-out restores both pieces of the previous live context.

The operation cannot be a sound safe borrowing guard in the current runtime.
Production already expresses slot exclusivity through `RunLease`, which owns
the exact boxed resident and exclusively borrows `ResidentStore`. A lexical
`&mut ProcessHeap` held by the arena guard would overlap the process mutation
and exact root inventory that the same lease must expose, while a guard without
that borrow cannot prove the resident heap remains alive. `Term` also carries
no region lifetime. The unsafe contract therefore names the real obligations:
one exact live lease, same-thread guard drop before lease disposition or heap
reclamation, and complete Store and `ProcessState` root enumeration for terms
allocated during the scope. Guards must be nested and dropped in reverse order;
forgetting one violates the unsafe contract. Each heap also owns a liveness
token. Heap teardown invalidates a leaked current pointer, and a nested guard
refuses to restore a previous heap whose token has died. These checks fail
closed after an integration bug; they do not replace the unsafe obligations.
Safe callers cannot enter the raw arena.

Code that must copy into a process heap may use `ProcessHeap::young_arena`. It
is unsafe because a returned `Term` carries no region lifetime. The caller must
place every copy into the same process's complete root set before collection and
must not inspect it across collection unless the collector traced and rewrote
it.

## Resource cleanup

Before a dead boxed resource is released, the collector calls the optional
`ResourceDropHook`. Hooks must not allocate into the heap being collected and
must not panic. Invocation order is unspecified.

Production uses `ForceCloseResourceDropHook`. It closes a resource only when
both the shared boxed term and its inner `ResourceRef` are on their final
reference. Another process or runtime table can therefore keep the resource
alive. Explicit close remains the preferred path for scarce resources.

## Statistics

`GcStats` reports kept and reclaimed machine words per pass, attributed to the
generation that allocated them. Arena cons cells count as two words. A region
ledger follows process-owned boxes across minor and major collections by
allocation identity and shallow size. This makes nested boxes visible without
recursively counting their children a second time.

On the supported 64-bit targets, each live ledger record stores two `usize`
values (16 bytes), before spare `Vec` capacity. A collection that reaches boxes
also retains their addresses in a temporary `Vec` and builds a `HashSet` to
reconcile those addresses with allocation generations. Pure-cons allocation
does not append ledger records, and an empty reconciliation set does not
allocate. This bookkeeping has correctness coverage but no isolated performance
measurement yet; the box-heavy cost remains a measurement lead rather than a
claim of negligible overhead.

`gc_cost` implements OTP's floor, proportional formula, and `INT_MAX` ceiling.
`GcAccounting` aggregates completed collections and reclaimed words for
`erlang:statistics(garbage_collection)`.

### Focused collection observation

The non-default `test-observability` feature exposes caller-thread reset and
take operations for exact collection counters and forwards the term crate's
separate physical-storage observer. Request counts are recorded at
the public minor, major, and hibernate entries. Pass counts are recorded only
by the collector cores, after policy has selected the pass, so a minor request
that escalates reports one minor request, one escalation, and one major/full
sweep pass without double-counting wrapper calls. Root slots are the
heap-bearing mutable slots in a runtime `Rootset`, or the value occurrences in
a snapshot entry's root slice. Immediate slots examined and rejected by the
scheduler never enter the runtime `Rootset`. Slots are counted once at the
request boundary, including when a minor request escalates, and are not the
terms reached recursively from those slots.

Young and old kept and dropped words have exactly the source-generation and
shallow BEAM-word meaning of `GcStats`. Minor promoted words are the surviving
young words transferred to old by a completed minor pass. Major evacuated
words are all surviving young and old words transferred to the fresh young
generation by a completed full sweep. With `unsafe-arena`, these are physical
region words copied by the Cheney collector. In the safe snapshot model there
are no tagged pointers or physical evacuation: the same counters describe the
BEAM-word claims of survivor occurrences moved between the model's generation
vectors. Taking a snapshot resets the calling thread's counters; no term
contents or addresses are retained.

Builds without `test-observability` contain neither the caller-thread storage
nor recording calls. The measurement surface does not change collector policy,
root discovery, movement, or reclamation. Stopped caller-thread snapshots can
be combined with `GcObservationSnapshot::merge_from`; the domain-owned merge
uses saturating field-wise addition and retains no thread or term identity.

All runtime collection entries execute while a scheduler owns the process
heap: ordinary slot-boundary collection, hibernate collection, and taskless
system-task collection. The non-distributed daemon therefore takes this
thread-local snapshot on each stopped scheduler thread and can merge a complete
runtime collection total. Async I/O producers do not own a `ProcessHeap` and do
not contribute collection passes outside those snapshots. Production residency
is fixed, so a process's passes remain attributed to its owner scheduler. A
future owner-granted transfer must end one lease before another owner can
collect the resident. The merged total retains no process identity.

This crate's root-slot total deliberately remains collection-wide: it includes
ordinary running-process, hibernate, and taskless entries. The scheduler owns a
separate `test-observability` snapshot at the ordinary running-process root
assembly seam when a diagnostic needs the X-register, Y-stack, and other-root
composition. Keeping that split in `dreamvm-sched` avoids teaching the collector
about scheduler-specific root categories and prevents hibernate or taskless
roots from being mislabeled as running-process roots.

`GcStats::elapsed` is the wall-clock time for the whole pass. The collector
cores (`gc_minor_arena`, `gc_minor_refs`, `gc_major_arena`, `gc_major_refs`)
leave it zero and each public entry point fills it, so every one of `gc_minor`,
`gc_minor_roots`, `gc_major`, `gc_major_roots`, `hibernate`, and
`hibernate_roots` reports a measured duration. For the hibernating collections
the measured span includes the compaction to the minimum footprint, which is
part of what `erlang:hibernate/3` does.

## Diagnostics

`DREAMVM_GC_VERIFY` checks that roots and old-space interiors no longer point
into reclaimed from-space. `DREAMVM_GC_LEAK_POISON` retains freed ranges long
enough to attribute stale and foreign pointers. Both are expensive debugging
aids; neither substitutes for a complete root set.

## Dependencies and exclusions

The only runtime dependency is `dreamvm-term` at layer 4. Higher layers own
scheduling, root gathering, process limits, message copying, and accounting
integration.

This crate does not own:

- atom lifetime;
- cross-process copying or off-heap retention stores;
- VM-level resource caps or hostile-tenant isolation;
- concurrent or incremental collection;
- JIT stack maps.

## Verification

Run both collector configurations:

```bash
cargo test -p dreamvm-gc
cargo test -p dreamvm-gc --doc
cargo test -p dreamvm-gc --features unsafe-arena
cargo test -p dreamvm-gc --features unsafe-arena --doc
cargo test -p dreamvm-gc --features term-heap-kernel-migration \
  --lib execution_word_proof
cargo test -p dreamvm-gc --features term-major-density-packet \
  --lib migration_major_packet
```

Changes to pointer classification, forwarding, rewriting, or reclamation also
run under Miri:

```bash
cargo +nightly miri test -p dreamvm-gc --features unsafe-arena collector
```

Use `just gate` for runtime integration changes. Relevant references:

- `docs/decisions/0008-differential-testing.md`
- `docs/decisions/0009-feature-gated-unsafe-performance.md`
- `docs/decisions/0013-narrow-term-representation.md`
- `docs/decisions/0041-separate-execution-words-from-term-ownership.md`
- `docs/design/term/execution-word-holder-inventory.md`
- `docs/stewardship/test-discipline.md`
- OTP `erts/emulator/beam/erl_gc.c`, `erl_vm.h`, and `erl_init.c`
