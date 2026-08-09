# 0044: Per-artifact native text ownership

Status: Accepted (amended by ADR 0050)
Date: 2026-08-08

Amended 2026-08-09 by ADR 0050: one VM-local `NativeCodeService` owns P3 and
the P4 binding directory for the first exact native surface. The code server
continues to own generation lifecycle and each exact module/literal owner,
while activations and continuations own outstanding binding leases. P3 and P4
proofs may precede C1 and C3 while unreachable, but production binding waits
for both cutovers and the initial C5 execution-word-safe local-region product,
`RunLease`, and statepoint contract.
The service closes build terminals and physical accounting and binds only
after the complete generation transaction commits. Nonadmitted routes use the
interpreter; `LegacyOwningAbi12` is rejection-only after 5b and residual old
global, thread-local, per-scheduler, and raw-target scaffolding is deleted at
the native switch. Later retained AOT objects enter through the same store and
binding service. The replacement product is default-off until a fresh
evidence-backed decision says otherwise.

Amends: ADR 0024 (`unsafe-jit` default), ADR 0038 (native artifacts), and
ADR 0042 (native products and generation bindings).

Relates to: ADR 0009 (unsafe performance paths), ADR 0034
(scheduler-owned code loading), ADR 0041 (execution words and storage
owners), and the
[native execution contract](../design/native/native-execution-contract.md).

## Context

ADR 0042 separates VM-neutral text from VM-local generation bindings, but it
does not select an executable-memory owner or a handoff out of Cranelift. The
current live path cannot supply that proof. Every scheduler hook owns one
long-lived `JITModule` and one `ArenaMemoryProvider`. Logical invalidation
retires cache and binding roots while finalized mappings stay allocated until
the compiler is explicitly freed or the process exits.

Retaining one fresh `JITModule` per artifact would move lifetime authority out
of the scheduler, but it would retain backend metadata and still require the
consuming unsafe `JITModule::free_memory` operation for reclaim. The default
`SystemMemoryProvider` also allocates independently and cannot guarantee that
all x86_64 PC-relative targets remain in range. A retained
`ArenaMemoryProvider` preserves placement, but its private allocation ledger
cannot become the exact artifact ledger selected here.

The existing static artifact seam provides a safer input. Pinned Cranelift
0.133.1 `ObjectModule` emits one complete relocatable object for a closed
definition graph. DREAM already joins that object to artifact-key-v2 and
manifest-v1 and rejects undefined or incompatible definitions and relocation
targets. The current admitted x86_64 subset contains only:

- allocated `.text*` sections holding exact definitions;
- allocated `.rodata*` sections holding immutable serialized runtime
  materials; and
- explicit 32-bit `PltRelative` `X86Branch` relocations with addend `-4`, from
  one text definition to another definition in the same artifact.

That is an admitted subset, not a claim about every object Cranelift can emit.
The loader selected here independently checks the complete allocated-section
and relocation inventories and rejects anything outside the subset.

The existing memmap2 0.2.3 dependency exposes safe anonymous mutable maps,
safe whole-map transitions from read-write to read-execute or read-only, and
RAII unmap on final drop. One text map keeps all admitted PC-relative edges in
one offset space. A separate material map preserves read-only, non-executable
data without requiring placement near text. On the selected x86_64 Linux
baseline the instruction cache is coherent; the loader records that explicit
disposition and still performs the required safe process-wide pipeline flush
before sealing.

The current C4 A+B artifact-selection work validates exact
`NativeExecutionProduct`, artifact-key-v2, manifest-v1, and typed fallback.
It does not map, relocate, seal, store, bind, publish, or invoke an artifact.
Those authorities remain phased below.

## Decision

### Retain the exact current execution product

In the current pre-5b era, `LegacyOwningAbi12` remains the only executable
`NativeExecutionProduct`. P1 and P2 use that exact product to prove text
ownership without publishing it. ADR 0050 forbids the later production service
from admitting that product: Slice 5b makes it rejection-only, and the initial
C5 packet selects a different execution-word-safe product after completed C3.
This decision does not select ABI major 2, `ExecutionWordV1`, a production
statepoint fingerprint, or a public AOT product.

The selected P1 and P2 construction path uses safe Rust and introduces no new
unsafe feature or unsafe category. This decision packet adds no implementation
or production route. The shipped `unsafe-jit` default continues to select only
`LegacyPerHookBindingV1` until Slice 5b ends that execution era. P3 and P4 may
then proceed as unreachable proofs, but production waits for completed C3 and
the initial C5 packet's fresh performance, density, regression, lifecycle, and
activation evidence. ADR 0024's existing measurements do not activate the
replacement.

Object emission and ownership tests may run without native invocation.
Neither an emitted object nor a sealed map grants generation, binding,
publication, dispatch, or call authority.

### P1: load one closed object into separate text and material maps

One P1 job consumes one `StaticModuleArtifact` produced by the existing
`ObjectModule` path. It creates one mandatory contiguous text map and at most
one separate immutable material map. Both maps have exactly one by-value owner
during construction.

The handoff proceeds in this order:

1. Emit the complete closed definition graph as one relocatable object and
   exact manifest. Validate their artifact identity before allocating maps.
2. Parse the object, require the exact 64-bit little-endian x86_64 ELF target,
   and join every definition, material, symbol, section, and relocation to the
   manifest. Inventory every allocated section, including an empty one.
3. Admit only `.text*` sections classified as text and `.rodata*` sections
   classified as read-only data. Reject writable data, BSS, TLS, unwind
   sections, unknown allocated sections even when empty, every named undefined
   symbol, and any allocated byte not owned by the admitted inventories.
4. Obtain the target page size through a safe platform API and require it to be
   nonzero and a power of two. Convert every size and ELF `sh_addralign` to
   `usize`. Reject a zero or non-power-of-two section alignment and any
   alignment greater than the page alignment proven for an anonymous map base.
   Compute the text, material, and page-rounded layouts with checked arithmetic;
   reject every conversion, addition, alignment, or extent overflow.
5. Revalidate the complete relocation inventory before creating or writing a
   map. The initial loader accepts only an explicit
   local `PltRelative` `X86Branch` relocation of width 32 and addend `-4` whose
   source and target are exact text definitions in this artifact. Derive the
   source-relative field offset from the exact source definition and section.
   Require checked `offset + 4 <= code_size`, then require the checked
   section-relative field end to be within the source-section extent. Only
   then derive the mapping-relative field, require its four-byte end within the
   text map, compute the signed delta in a wider integer, require that it fits
   `i32`, and retain the planned four-byte patch. Reject all external,
   undefined, cross-artifact, text-to-data, data-to-text, data-to-data,
   section-relative, absolute, GOT, TLS, implicit-addend, and unknown
   relocations before any map write.
6. Create exact logical-length anonymous `MmapMut` values. They remain
   read-write (RW). Before the first copy or write of any kind, verify that each
   actual map base has the target page alignment and that every checked
   `base + section_offset` satisfies that section's admitted `sh_addralign`.
   Copy text and material bytes, then apply the fully validated patches, only
   through checked mutable slices. No map is executable during construction.
7. Convert the material map, when present, to a read-only (R) `Mmap`. Convert
   the text map to a read-execute (RX) `Mmap`. Record the x86_64 coherent-cache
   disposition and complete the required safe multi-thread pipeline flush.
   Failure at either transition or pipeline synchronization drops all
   unpublished maps.
8. Move the finalized maps by value into one unpublished artifact draft. Drop
   object bytes, parser state, symbol maps, layout scratch, and every other
   build-only allocation before the artifact becomes leaseable.

The resulting ownership shape is exact:

```text
unpublished artifact draft
  text Mmap                 one contiguous read-execute map
  optional material Mmap   one read-only map
```

P1 creates no inner `Arc`. P2 must validate and consume the draft before the
resulting `TextArtifact` may be placed in an `Arc`. Bindings and leases later
clone `Arc<TextArtifact>`, never either map separately.

Mapping provenance is a private owner identity minted with the draft. It
authenticates every internal range and offset. A virtual address, artifact
digest, source digest, definition ordinal, or equal byte sequence cannot
reconstruct that provenance. Two independently loaded artifacts with equal
bytes remain distinct lifetime authorities.

### P2: seal a VM-neutral closed `TextArtifact`

P2 consumes the P1 draft and creates an unpublished immutable artifact. Its
safe, value-only identity, ledger, and unwind schemas live in
`dreamvm-native-code`; the concrete map owner remains private to
`dreamvm-jit-cranelift`.

The artifact seal contains:

- the complete canonical artifact key and exact
  `NativeExecutionProduct`;
- producer, target, CPU, code-generation, and source provenance;
- a canonical definition inventory with checked text-relative offsets,
  lengths, alignments, roles, and entry ordinals;
- every relocation's source definition, site offset, width, kind, addend, and
  exact local target;
- each map's requested content bytes, aligned logical extent, page-rounded
  mapped extent, target page size, requested section alignments, verified
  actual alignments, internal and tail padding, and final protection;
- exact descriptor, source-map, material, and platform-unwind byte extents;
  and
- one typed target-cache, pipeline, and platform-unwind disposition.

The ledger records the temporary object length and build-scratch peak
separately from steady artifact ownership. Object bytes and scratch do not
count as retained artifact memory after seal. The accounting distinguishes
mapped pages from physical residency. RSS, kernel metadata, allocator headers,
page-table cost, and any other value the owner cannot observe stay explicitly
unavailable rather than being estimated.

Every relocation closes before the seal is constructed. The current subset
permits only same-artifact text targets. VM-local helpers, literals, imports,
epochs, dispatch, and other runtime state resolve indirectly through
`CodeCtx`; they never become direct text relocations. Unknown externals,
unresolved locals, another artifact's address, any material-section target,
targets outside the declared range, a relocation field that crosses its source
definition or source section, relocation arithmetic overflow, and disagreement
between object and manifest reject the complete artifact.

The initial platform-unwind disposition for `LegacyOwningAbi12` is the typed
`NotRegisteredForProduct` value. The loader rejects allocated unwind sections
and performs no operating-system registration. It is not `None`, an empty
table, a zero digest, or a claim that emitted bytes were registered.

A later product may select `Registered` only after a separate decision owns
independently generated table bytes and a registration guard. Registration
must succeed before the artifact becomes leaseable, and final destruction must
deregister after the last code lease but before map destruction. P1 and P2
authorize none of that work.

No public API returns a raw pointer, integer address, `'static` executable
slice, or function pointer from a `TextArtifact`. Safe callers use definition
ordinals and checked offsets. A future invocation adapter may derive an entry
address only while borrowing the exact artifact and generation-binding leases.
That adapter remains outside P1 and P2 and requires its own admitted route.

### P3: retain artifacts in one bounded VM-local store

The first production store is non-evicting and belongs to one VM. One opaque
backend-neutral owner is rooted in the scheduler's shared `Environment`; all
scheduler hooks for that VM receive the same service. The lower scheduler and
interpreter layers do not depend on Cranelift. The concrete store stays in the
JIT adapter behind that opaque owner.

The store keys by the complete canonical artifact identity and closed
definition closure, never by a digest alone. It reserves artifact count, text
mapped bytes, material mapped bytes, metadata, build outcomes, and joiners
before a build starts. Same-identity requests join one bounded build. An
already stored hit remains usable at capacity. An absent request that exceeds
a cap, observes close, or cannot reserve its terminal outcome returns typed
non-native fallback and creates no partial entry.

There is no eviction in P3. VM close rejects new builds, resolves or cancels
builders, closes binding admission, and drops store roots. An artifact stays
mapped while any binding, active call, helper, exit, parent, statepoint, or
suspended continuation holds its artifact lease. Its maps are destroyed when
the last `Arc<TextArtifact>` drops.

The artifact remains VM-neutral even though the first store is VM-local. Two
VMs may prove compatible identities, but P3 gives each VM a distinct store and
mapping provenance. Host-wide sharing, cross-VM cache coordination, eviction,
and a process-global store belong to the continuation program.

### P4: join text to a committed generation and publish once

P4 begins only after P1 through P3 pass. The code server mints the exact
committed-generation capability only after code-server commit, NIF bookkeeping,
dispatch registration, module-generation increment, and code-cache epoch bump
all succeed. A later request asks the service to mint one non-cloneable
`BindingOpen` in its directory for that callable current or old generation
capability.

The open joins one sealed generation to one compatible stored artifact. It
builds a complete unpublished `CodeBinding` with imports, helpers, dispatch,
epochs, runtime fingerprints, and leases on the compatible artifact and exact
code-server-owned literal owner. The code server retains generation lifecycle
and module/literal ownership. Consumption revalidates the table, VM,
generation, lifecycle, route, product, provider prefixes, and runtime
fingerprints, then atomically publishes the entry and context pair. Success or
abandonment consumes the open once.

Current and old generations get distinct bindings even when their source and
artifact identities match. A late compile may leave compatible text in the
VM-local store, but a replaced, purging, or retired generation cannot publish
it. No compile request, source digest, artifact digest, raw pointer, address
registry, or current-code lookup can mint the seal or open.

P4 does not by itself delete residual `LegacyPerHookBindingV1` source. Slice
5b has already made every legacy route incapable of native publication. ADR
0050 later admits only its exact local surface through the new transaction;
every excluded route stays interpreter-only. Active and suspended leases must
cover the complete purge matrix before residual bridge source is removed.

### Static linked text is not relabeled

An entry linked into the process image is not independently owned by DREAM and
cannot satisfy P1 by being wrapped in an `Arc`. Static key-v2 and manifest-v1
classification remains valid source and product evidence, but a linked raw
entry is not a sealed `TextArtifact` under this decision.

The selected loader consumes the relocatable object before static linking and
supports only the exact P1 subset. It is not a general object loader, dynamic
library loader, foreign-symbol resolver, or
`TextArtifact::from_raw_pointer` escape hatch. The retained-static route stays
inside current pre-5b `LegacyPerHookBindingV1`; Slice 5b makes it
nonexecutable. A later AOT route needs independently owned backing satisfying
the same seal, ledger, lease, and reclaim rules under the new product.

### Failure terminals and final map destruction

Every transition is publication-free until P4 consumes a `BindingOpen`.

- Object emission, identity join, parsing, section inventory, target-page or
  section-alignment validation, checked layout, actual-address alignment, copy,
  relocation, protection, cache-disposition, or pipeline failure drops every
  temporary object, scratch allocation, and unpublished map.
- An unsupported allocated, writable, unwind, or relocation section fails the
  complete artifact. The loader never partially accepts a wider object.
- Closure, ledger, unwind-disposition, or seal failure after P1 drops the
  unpublished artifact draft and its maps.
- Store refusal or close after seal drops the unpublished artifact unless an
  already admitted bounded owner retains it. It creates no binding.
- Builder cancellation resolves every joiner to typed fallback and either
  transfers one complete sealed artifact to the store or drops the draft. It
  leaves no reserved outcome or partial entry.
- Binding construction, stale-open, duplicate-publication, and lifecycle
  failure abandon the one-shot open and any unpublished binding. They may
  retain compatible VM-neutral text but publish no entry or context.

The by-value maps rely on memmap2 RAII for final unmap. Rust `Drop` cannot
return a fallible close result, so production accounting records final-owner
destruction and map-drop completion rather than fabricating a recoverable
unmap status. The implementation must contain any dependency unwind so a
`TextArtifact` destructor does not unwind, but containment does not restore
leaseability or claim that a failed destructor reclaimed the address range.

Tests may retain stale numeric coordinates only for an isolated-child
operating-system mapping query after final drop. They never reconstruct,
read, write, or invoke a pointer from those coordinates. Such observation is
test evidence, not production lifetime authority.

### Safe and unsafe ownership

Safe Rust owns object parsing, section and relocation validation, checked
layout and relocation arithmetic, anonymous map construction, mutable slice
copying, whole-map read-only and read-execute transitions, the x86_64 coherent
cache disposition, pipeline synchronization, mapping RAII, canonical
identities, ledgers, seals, store caps, binding opens, and lease accounting.

P1 and P2 add no DREAM unsafe operation, unsafe trait implementation, raw
construction slice, custom executable-memory allocator, or unsafe feature.
Unsafe inside a dependency's safe API is governed by that dependency, not
copied into DREAM.

The initial loader rejects every non-x86_64 target. A later target that needs
an unsafe region cache clear, another relocation family, or different mapping
semantics requires explicit admission and evidence; target expansion cannot
silently widen this safe subset.

This decision does not authorize pointer-to-entry conversion, invocation,
publication, raw frame or context access, platform-unwind registration,
statepoint mutation, or a new execution fast path. Existing unsafe execution
remains inside the separately governed `unsafe-jit` bridge only in the current
pre-5b era. Slice 5b disables it. P4 remains unreachable until a later
activation ADR admits the replacement after C3.

### Evidence and activation gates

The safe-design spike used the committed pinned-OTP
`jit_shared_callout_literals.beam` fixture. Pinned Cranelift 0.133.1 emitted
one 278-byte `.rodata` section and five `.text.subsection` sections containing
3,686 bytes. Checked alignment produced a 3,688-byte text layout. The object
contained three admitted local relocations and no undefined, data, or unknown
relocation. The spike loader produced one 4,096-byte read-execute map and one
4,096-byte read-only map on the baseline host, proved a 4,096-byte target page,
validated each actual map base against that page alignment, and validated all
six checked `base + section_offset` addresses against their section alignments
before the first copy or write of any kind. It completed the pipeline flush and
observed both mappings absent after final drop. The temporary object was 6,856
bytes.

That fixture proves the implemented spike for the current admitted subset. It
does not prove universal Cranelift object coverage, every DREAM recipe, or
production publication. P1 implementation requires committed fixtures that
exercise every admitted definition role and relocation shape, plus mutation
tests that reject each excluded section, target, encoding, addend, and width.
The bounds packet includes a relocation at `code_size - 1` whose four-byte
field remains inside the whole text map but crosses its source definition, plus
a field that crosses its source-section extent. Alignment mutations cover a
zero, non-power-of-two, and above-page `sh_addralign`, a zero or non-power-of-two
target page size, and page-rounding or layout overflow.

P1 also requires an isolated x86_64 Linux child-process proof that observes RW
construction, validates each actual map base against the target page alignment,
and validates every checked `base + section_offset` address against its section
alignment before the first copy or write of any kind. It then observes final RX
text, final R material storage, no RWX interval, retention through an extra
outer artifact lease, and absence after final drop. Failure injection repeats
the observation after every post-map terminal.

The owner reports load-agnostic facts that do not need a quiet host:

- temporary object and layout-scratch peak bytes;
- text and material content, aligned logical, page-rounded mapped, internal
  padding, and tail-padding bytes;
- target page size, requested section alignments, and verified actual section
  alignments;
- map, definition, material, and relocation counts;
- final protection, cache, pipeline, and unwind dispositions;
- build-stage failures, sealed artifacts, final-owner drops, and store and
  lease totals; and
- values such as RSS, page-table cost, and allocator metadata as unavailable.

P2 requires mutation tests for the complete seal and public compile proofs
that reject raw pointer extraction and construction from a raw address. P3
requires bounded singleflight, cap, cancellation, close, last-lease, one-VM,
two-VM, and exact memory-conservation tests. P4 retains the full route, reload,
current/old, purge, stale compile, tracing, deoptimization, suspension,
shutdown, and exhaustion matrix selected by ADR 0042.

Before production activation, P3 and P4 add representative performance,
density, regression, interpreter-equivalence, pinned-OTP, multi-VM, shutdown,
reload, and purge evidence. Production also waits for C1, the completed C3
resident cutover with production `RunLease`, and the minimum C5 packet. That
packet admits only ADR 0050's exact local surface, whose first call consumes
the run lease. Any new speed-motivated unsafe work requires fresh ADR 0009
evidence, and the replacement starts default-off unless an explicit
evidence-backed decision changes that posture. This decision supplies no
production benchmark or activation result.

## Consequences

- Finalized text and immutable materials become normal Rust lifetime owners
  without preserving a `JITModule` or adding a local unsafe mapping kernel.
- Separate whole maps preserve contiguous PC-relative text and non-executable
  read-only materials.
- Complete local relocation closure makes one artifact lease sufficient for
  every currently admitted direct text edge. Wider relocations fail closed.
- Exact page, padding, scratch-peak, and metadata ledgers replace arena-size
  estimates while keeping unavailable physical costs explicit.
- The first store removes per-scheduler text ownership without imposing a
  host-wide lookup or eviction policy on the common one-VM path.
- Platform unwind state remains explicit and unregistered for the current
  product.
- The current executable path, static linked ownership, public guides and
  rustdoc, CLI behavior, native ABI, term representation, and statepoint
  admission are unchanged by this documentation-only decision.
