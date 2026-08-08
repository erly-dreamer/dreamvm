# 0044: Per-artifact native text ownership

Status: Accepted
Date: 2026-08-08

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

The pinned Cranelift 0.133.1 API establishes the available seam:

- `JITBuilder::memory_provider` moves a boxed
  `JITMemoryProvider + Send` into one `JITModule`;
- `JITModule::finalize_definitions` resolves relocations before it invokes the
  provider's `finalize` method;
- finalized function and data pointers remain valid until the consuming
  unsafe `JITModule::free_memory` operation invalidates them;
- ordinary drop does not call that operation, and the built-in arena and
  system providers intentionally leak finalized mappings; and
- the optional `wasmtime-unwinder` support retains private exception-table
  bytes in `JITModule` and offers a borrowing lookup. DREAM does not enable
  that feature, and it is not an operating-system registration and
  deregistration owner.

The current C4 A+B artifact-selection work validates exact
`NativeExecutionProduct`, artifact-key-v2, manifest-v1, and typed fallback.
That work proves none of the ownership sequence selected here. In particular,
an exact static catalog entry or a finalized raw pointer does not prove an
independent mapping owner, a sealed `TextArtifact`, a VM-local text store, a
committed generation, or a one-shot publication capability.

The next C4 work needs a contract that can fail and reclaim at every boundary,
keeps the interpreter safe when the replacement is absent, and does not
inherit ADR 0024's evidence for a different unsafe owner.

## Decision

### Retain the exact current execution product

`LegacyOwningAbi12` remains the only executable `NativeExecutionProduct`.
This decision selects replacement text ownership inside that exact product. It
does not select ABI major 2, `ExecutionWordV1`, a production statepoint
fingerprint, or a public AOT product.

The replacement executable-memory implementation is reserved under the
per-crate feature name `unsafe-text-artifact-memory`. No such Cargo feature or
implementation exists in this decision packet. When implemented, the feature
is nondefault and is not implied by `unsafe-jit`. Enabling it without an
execution feature may build and test ownership but cannot invoke text.

With both executable-memory features off, `dreamvm-jit-cranelift` retains its
safe compiler and interpreter fallback. The shipped `unsafe-jit` default
continues to select only `LegacyPerHookBindingV1` until a later ADR records
fresh ADR 0009 evidence, feature-matrix coverage, and an activation or
default-on decision for the replacement. ADR 0024's existing measurements do
not transfer.

### P1: own one mapping per closed compile graph

The first packet introduces an inactive custom Cranelift provider and a
private mapping owner. One compile job creates one checked contiguous
reservation sized for one complete closed definition graph. The provider
suballocates executable and read-only segments from that reservation, records
every allocation, applies final protections, performs required instruction
cache and pipeline synchronization, and owns the exact unmap operation.
Construction pages are writable only before finalization, executable pages are
never writable and executable at once, and no entry is invoked before final
protection and synchronization. Nonempty writable artifact storage is rejected
at seal because a `TextArtifact` is immutable.

The build-time ownership shape is exact:

```text
artifact builder Arc<MappingBacking>
  + provider Arc<MappingBacking> inside one JITModule
```

No third backing reference is permitted. The handoff proceeds in this order:

1. Declare and define the complete graph in one fresh `JITModule` using the
   custom provider.
2. Finalize the module. Cranelift resolves its relocations before the provider
   applies final protection and cache synchronization.
3. While the module is still live, validate every finalized address against
   the mapping provenance and convert it to a checked mapping-relative offset.
   Capture the provider allocation facts and backend definition and relocation
   facts that P2 will validate. P1 does not seal their closure or ledger.
4. Drop the `JITModule`. This drops the provider's build reference without
   freeing the mapping because the artifact builder retains its one reference.
5. Call `Arc::try_unwrap` on the artifact-builder reference. Failure means an
   unexpected owner escaped. It rejects the artifact and terminally closes the
   unpublished backing before dropping the returned `Arc`.
6. Move the recovered `MappingBacking` by value into one unpublished artifact
   draft. P2 must validate and consume that draft before the resulting
   `TextArtifact` may be placed in an `Arc`.

Step 6 is the sole-owner handoff. The draft and resulting `TextArtifact` own
their mapping by value. Bindings and leases clone `Arc<TextArtifact>`, never an
`Arc` to its backing. No provider, module, artifact-builder permit, definition
record, or diagnostic keeps a second mapping owner alive.

The provider's trait-required unsafe `free_memory` adapter and the backing's
unpublished failure-close operation are idempotent and terminal. The selected
handoff does not call `JITModule::free_memory`; ordinary module drop releases
only the provider reference. Any direct free used by a failure test closes the
backing and makes later handoff impossible.

Mapping provenance is a private allocation identity minted with the backing.
It authenticates every internal range and offset. A virtual address, artifact
digest, source digest, or definition ordinal cannot reconstruct that
provenance. Two mappings with identical bytes remain different lifetime
authorities.

### P2: seal a VM-neutral closed `TextArtifact`

P2 consumes the P1 handoff and creates an unpublished immutable artifact. Its
safe, value-only identity, ledger, and unwind schemas live in
`dreamvm-native-code`; the concrete artifact owner, mapping owner, and raw
adapter remain private to `dreamvm-jit-cranelift`.

The artifact seal contains:

- the complete canonical artifact key and exact
  `NativeExecutionProduct`;
- producer, target, CPU, code-generation, and source provenance;
- a canonical definition inventory with checked text-relative offsets,
  lengths, alignments, roles, and entry ordinals;
- every relocation's source definition, site offset, width, kind, addend, and
  typed target;
- every executable and read-only segment, requested allocation, aligned
  extent, final protection, committed page interval, reservation interval,
  padding, and unused reservation extent;
- exact descriptor, source-map, and platform-unwind byte extents; and
- one typed platform-unwind disposition.

The accounting distinguishes mapped and protection-committed pages from
physical residency. RSS, kernel metadata, allocator headers, and page-table
cost that the owner cannot observe stay explicitly unavailable rather than
being estimated.

Every relocation closes before the seal is constructed:

- a local target names an exact definition in the same artifact and resolves
  inside the authenticated mapping;
- a direct external target names a product-declared process-image trampoline
  or libcall with its canonical symbol, complete signature, and ABI
  fingerprint in the artifact identity; and
- VM-local helpers, literals, imports, epochs, dispatch, and other artifact
  text resolve indirectly through `CodeCtx` and never appear as direct text
  targets.

Unknown externals, unresolved locals, another artifact's address, targets
outside the declared range, relocation arithmetic overflow, and disagreement
between compiler and finalized inventories reject the complete artifact. A
single artifact lease therefore closes every direct text edge. The seal stores
typed targets and offsets, not the concrete external or mapping addresses used
during validation.

The initial platform-unwind disposition for `LegacyOwningAbi12` is a typed
`NotRegisteredForProduct` value. It is not `None`, an empty table, a zero
digest, or a claim that emitted unwind bytes were registered with the host.
Cranelift's optional private exception data cannot fill this role.

A later product may select `Registered` only when it owns independently
generated table bytes and an RAII registration guard. Registration succeeds
before the artifact becomes leaseable. The artifact owns the guard, and final
destruction deregisters it after the last code lease but before the mapping is
unmapped. Partial registration rolls back in that order. A target without a
reliable registration and deregistration API remains unsupported.

Platform unwind registration is separate from a BEAM unwind, typed native
exit, exception reconstruction, or statepoint descriptor. P2 creates none of
those runtime authorities and does not fabricate a statepoint fingerprint.

No public API returns a raw pointer, integer address, `'static` executable
slice, or function pointer from a `TextArtifact`. Safe callers use definition
ordinals and checked offsets. The small unsafe invocation adapter may derive
an entry address only while it borrows the exact artifact and generation
binding leases, and the derived value cannot escape that call.

### P3: retain artifacts in one bounded VM-local store

The first production store is non-evicting and belongs to one VM. One opaque
backend-neutral owner is rooted in the scheduler's shared `Environment`; all
scheduler hooks for that VM receive the same service. The lower scheduler and
interpreter layers do not depend on Cranelift. The concrete store stays in the
JIT adapter behind that opaque owner.

The store keys by the complete canonical artifact identity and closed
definition closure, never by a digest alone. It reserves count, mapped bytes,
committed bytes, artifact metadata, build outcomes, and joiners before a build
starts. Same-identity requests join one bounded build. An already stored hit
remains usable at capacity. An absent request that exceeds a cap, observes
close, or cannot reserve its terminal outcome returns typed non-native
fallback and creates no partial entry.

There is no eviction in P3. VM close rejects new builds, resolves or cancels
builders, closes binding admission, and drops store roots. An artifact stays
mapped while any binding, active call, helper, exit, parent, statepoint, or
suspended continuation holds its artifact lease. Its mapping is reclaimed
when the last `Arc<TextArtifact>` drops.

The artifact remains VM-neutral even though the first store is VM-local. Two
VMs may prove compatible identities, but P3 gives each VM a distinct store and
mapping provenance. Host-wide sharing, cross-VM cache coordination, eviction,
and a process-global store belong to the continuation program.

### P4: join text to a committed generation and publish once

P4 begins only after P1 through P3 pass. The complete scheduler-owned load
transaction mints `CommittedGenerationSeal` after code-server commit, NIF
bookkeeping, dispatch registration, module-generation increment, and
code-cache epoch bump all succeed. A later request for one callable current or
old generation mints one non-cloneable `BindingOpen`.

The open joins one sealed generation to one compatible stored artifact. It
builds a complete unpublished `CodeBinding` with exact literals, imports,
helpers, dispatch, epochs, runtime fingerprints, and an artifact lease.
Consumption revalidates the table, VM, generation, lifecycle, route, product,
provider prefixes, and runtime fingerprints, then atomically publishes the
entry and context pair. Success or abandonment consumes the open once.

Current and old generations get distinct bindings even when their source and
artifact identities match. A late compile may leave compatible text in the
VM-local store, but a replaced, purging, or retired generation cannot publish
it. No compile request, source digest, artifact digest, raw pointer, address
registry, or current-code lookup can mint the seal or open.

P4 does not by itself delete `LegacyPerHookBindingV1`. Every dynamic and
retained-static publication route must use the new transaction or become
incapable of native publication, and active and suspended leases must cover
the complete purge matrix before the bridge is removed.

### Static linked text is not relabeled

An entry linked into the process image is not independently owned by DREAM and
cannot satisfy P1 by being wrapped in an `Arc`. Static key-v2 and manifest-v1
classification remains valid source and product evidence, but a linked raw
entry is not a sealed `TextArtifact` under this decision.

The retained-static route stays inside `LegacyPerHookBindingV1` until a later
implementation gives it an independently owned backing that satisfies the
same seal, ledger, lease, and reclaim rules. This decision does not introduce a
runtime object loader, dynamic library loader, copy-relocator, or
`TextArtifact::from_raw_pointer` escape hatch.

### Failure terminals

Every transition is publication-free until P4 consumes a `BindingOpen`.

- Reservation, allocation, lowering, definition, Cranelift relocation,
  finalization, protection, cache synchronization, or pointer-to-offset failure
  drops any live fresh module and all builder references. The last backing
  owner unmaps every partial or finalized range.
- Closure, ledger, unwind-disposition, or seal failure after the P1 handoff
  drops the unpublished artifact draft and unmaps its complete backing.
- A caught Cranelift finalization panic poisons only that compile job, drops
  its fresh module, and follows the same unmap path. No long-lived module is
  reused after partial finalization.
- Unexpected backing ownership at `Arc::try_unwrap` is a typed compiler
  invariant failure. It publishes no artifact, terminally closes the backing,
  and makes every remaining unpublished backing reference unusable.
- Unwind registration failure rolls back registered state before unmapping.
  An implementation whose deregistration cannot be made non-panicking and
  ownership-safe remains unsupported.
- Store refusal or close after seal drops the unpublished artifact unless an
  already admitted bounded owner retains it. It creates no negative cache or
  binding.
- Builder cancellation resolves every joiner to typed fallback and either
  transfers one complete sealed artifact to the store or drops the draft. It
  leaves no reserved outcome or partial entry.
- Binding construction, stale-open, duplicate-publication, and lifecycle
  failure abandon the one-shot open and any unpublished binding. They may
  retain compatible VM-neutral text but publish no entry or context.

Destructors do not panic. Tests may retain a stale numeric address only for an
operating-system mapping query after final drop. No test or diagnostic
dereferences an address after its lease ends. An operating-system unmap error
records an implementation-invariant failure and never reports the mapping as
reclaimed; it leaves closed, unreachable text rather than restoring
leaseability.

### Safe and unsafe ownership

Safe Rust owns canonical identities, checked offset arithmetic, graph and
relocation validation, ledgers, unwind-disposition values, store caps,
singleflight state, seals, generation state, binding opens, lease accounting,
and failure classification.

The unsafe module is limited to executable mapping reserve, protection and
unmap operations; the Cranelift provider's required raw allocation and free
methods; instruction-cache and pipeline synchronization; narrowly justified
`Send` and `Sync` for a finalized immutable mapping; optional platform unwind
registration; raw byte access during construction; and final pointer
derivation and invocation under live leases. Every unsafe operation states its
mapping state, bounds, protection, thread, and lifetime preconditions.

### Evidence and activation gates

P1 requires a baseline x86_64 Linux child-process proof over a committed real
`.beam` closed-graph fixture produced with the `mise.toml`-pinned OTP. An OS
mapping query must observe the complete reservation and finalized executable
intervals, observe them retained by an extra test-only outer lease on the
by-value artifact draft without cloning the backing, and observe every interval
absent immediately after the final outer lease drops. Internal drop counters
alone cannot establish reclaim. Failure injection repeats the query after each
post-reservation terminal.

P2 requires mutation tests for definitions, segments, page intervals,
protections, offsets, local and external relocations, descriptor and source-map
extents, product identity, and unwind disposition. Public compile proofs reject
raw pointer extraction and construction from a raw address.

P3 requires bounded singleflight, cap, cancellation, close, last-lease,
one-VM, two-VM, and exact memory-conservation tests. P4 retains the full route,
reload, current/old, purge, stale compile, tracing, deoptimization,
suspension, shutdown, and exhaustion matrix selected by ADR 0042.

Before implementation or activation, the replacement needs fresh ADR 0009
evidence against the feature-off interpreter on a named production workload,
safe-versus-native semantic equivalence, the unsafe feature matrix, sanitizer
or equivalent coverage, and replacement-versus-legacy ownership and density
accounting. A later ADR decides whether the evidence permits production
admission or a default-on change. This decision supplies no benchmark result.

## Consequences

- Finalized text can become a normal Rust lifetime owner without preserving a
  `JITModule` or trusting ordinary provider drop.
- Complete local and external relocation closure makes one artifact lease
  sufficient for every direct text edge.
- Exact page and metadata ledgers replace arena-size estimates while keeping
  unavailable physical costs explicit.
- The first store removes per-scheduler text ownership without imposing a
  host-wide lookup or eviction policy on the common one-VM path.
- Platform unwind state has an explicit owner and destruction order instead of
  being inferred from compiler flags or private module bytes.
- The current executable path, static linked ownership, public guides and
  rustdoc, CLI behavior, native ABI, term representation, and statepoint
  admission are unchanged by this docs-only decision.
