# Native execution contract

## Status and outcome

Status: Selected contract for C0. The inactive P1 loader, private caller-scoped
accounting, P2 `TextArtifact` seal, and bounded VM-local P3 store are
implemented. The P3 request remains unreachable. The code-server half of P4
retains the original `CommittedGenerationSeal` only after the complete
load publication transaction and issues one exact generation admission. Idle
admission retains no callable activation count. The service binding directory, `BindingOpen`,
`CodeBinding`, and production adoption remain absent. The owning work is the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).
Production adoption belongs to C4 and C5.

ADR 0050 fixes the current-versus-selected disposition for this contract:

- current production before Slice 5b executes only `LegacyOwningAbi12`
  through default-on `LegacyPerHookBindingV1`;
- Slice 5b deletes that owning-term admission and makes every generated route
  interpreter-only, with the legacy tag retained solely to reject stale
  artifacts;
- P3 and P4 proofs may proceed while unreachable, but no native binding opens
  for execution until C1, the complete C3 resident cutover with production
  `RunLease`, and the minimum C5 packet are authority; and
- the initial C5 packet selects a new exact product whose first local call
  consumes production `RunLease`. That product is initially default-off and
  inherits none of ADR 0024's evidence.

The code server owns current and old generation lifecycle and each exact
module/literal owner. The VM-local service owns a binding directory keyed by
exact capabilities received after the code-server commit. Its bindings lease
the code-server literal owner and compatible text. Activations and
continuations own every outstanding `CodeBindingLease` minted from those
entries. Rows below that describe the legacy bridge or broad route conversion
are current-state inventory, not permission to retain legacy admission after
5b or to delay a durable holder until C2.

[ADR 0042](../../decisions/0042-native-execution-products-and-generation-bindings.md)
closes the compatibility and lifetime rules that native producers, artifact
assembly, code loading, schedulers, and generated execution must share.
[ADR 0044](../../decisions/0044-per-artifact-native-text-ownership.md)
closes the earlier executable-mapping and `TextArtifact` handoff. The outcome
is one safe ordering:

```text
VM-neutral source and closed graph plan
  -> exact closed execution product
  -> closed ObjectModule emission and inspection
  -> checked read-write text and material maps
  -> read-execute text and read-only material seal
  -> sealed closed-graph artifact in one VM-local store
  -> complete committed VM generation
  -> one-shot binding open
  -> unpublished exact-generation binding
  -> atomic native publication
  -> production RunLease consumption
  -> activation-owned binding lease and purge
```

The arrows are authority transitions, not claims that the named types exist in
production. The per-hook execution bridge is retired.
[ADR 0053](../../decisions/0053-execution-word-integer-native-product.md) selects
the exact replacement integer product and artifact commitments; production
invocation remains gated on its root, lease, lifetime and execution evidence.

## Authorities that must not collapse

| Identity or authority | Domain | What it proves | What it cannot prove |
| --- | --- | --- | --- |
| `RawBeamSha256` | VM-neutral | Equality of complete source bytes | A VM load, current or old status, or code lifetime |
| `NativeExecutionProduct` | VM-neutral and closed | Exact generated/runtime semantic product | A concrete loader layout or VM binding |
| `PersistentArtifactKey` | VM-neutral | Exact source, product, compiler, target, and immutable code inputs | A callable generation or successful registration |
| `TextArtifactDescriptor` | VM-neutral declaration | Canonical descriptor and key bytes plus arithmetically closed placements and memory ledger | Physical map existence, bytes, protection, ownership, or lifetime |
| `TextArtifact` | VM-neutral | By-value ownership of immutable text and optional material maps, its closed direct-relocation graph, exact ledger, and typed platform-unwind disposition | Literals, imports, dispatch, epochs, purge state, or a platform registration it does not own |
| `CommittedGenerationSeal` | Code server, one VM load transaction | The complete coordinated load publication committed and the exact code-server-owned generation capability exists | Native text compatibility, a second generation owner, or permission to publish twice |
| `BindingOpen` | Service binding directory, exact code-server capability, and route | One late attempt may construct and publish a binding keyed by that capability | Generation lifecycle, reuse after publication, replacement, or purge |
| `CodeBinding` | One service entry keyed by an exact VM generation capability | Imports, helpers, dispatch, epochs, and leases on the code-server-owned literal owner and compatible text for that generation | Ownership of current or old generation status, literal storage, source equality with another generation, or host-global state |
| `CodeBindingLease` | One activation or continuation | Binding and required text remain alive through that use | Service ownership of the lease, admission of another definition, or generation lifecycle |

Content equality is intentionally weaker than lifetime identity. Two VMs may
have equal source, key, and canonical artifact identities while P3 owns
distinct stores, mapping provenance, and bindings and their code servers own
distinct generations. One VM may load identical bytes twice, move the first
generation to old in the code server, and give current and old separate
service bindings that lease the same artifact.

The private accounting precursor is physical-owner observation metadata. It
has no scalar provenance or VM identity and never participates in manifest,
load-fact, or `TextArtifact` content equality. P3 may root one observer
scope per VM. A future host-shared store may change that observer policy
without changing the VM-neutral P2 content schema. It records physical draft
construction before the fallible construction checkpoint, separately from a
successful load. Exact snapshots conserve attempts into failure or success and
constructed drafts into final-owner drops or a live draft or artifact owner.

## Frozen C4 text-ownership packets

C4 text ownership crosses four boundaries in order:

| Packet | Output authority | Required proof | Still forbidden |
| --- | --- | --- | --- |
| P1 | Private safe loader plus by-value text and optional material maps | Inspect one complete `ObjectModule` product, admit only the exact current section and relocation subset, and bound every four-byte field against its source definition's `code_size`, source-section extent, and mapping-relative text-map extent. Before the first copy or write of any kind, validate each actual map base against target-page alignment and every checked `base + section_offset` address against its section alignment. Copy and relocate while read-write, seal text read-execute and material read-only, retire object scratch, and observe OS reclaim after the final owner | Artifact publication, store insertion, generation authority, raw-pointer escape, or invocation |
| P2 | Unpublished VM-neutral sealed `TextArtifact` | Join the non-authoritative descriptor to immutable draft facts and actual maps. Prove minimal section and page layout, exact canonical descriptor and key allocations, every inventory and owner payload, non-overlapping P1 and P2 scratch peaks, actual material and relocation bytes, cache, pipeline, and typed unwind state with every local text edge closed | VM-local literals, helpers, dispatch, statepoint certificate, or a callable raw entry |
| P3 | One bounded non-evicting text store rooted in the shared VM `Environment` | All schedulers share one store; cap, singleflight, synchronized close, terminal outcome, one-VM, two-VM, exact retained-byte lifetime, bounded container-capacity, and typed-unavailable overhead evidence pass | Host-wide sharing, eviction, complete process-memory accounting, or native publication |
| P4 | Exact-generation `CodeBinding` published in the service directory through one consumed `BindingOpen` | Code-server-owned committed-generation capability, late revalidation, atomic publication, stale-result rejection, and activation- and continuation-owned lease conservation | Service ownership of generation lifecycle or outstanding leases; publication by compile request, digest, address, or current-code lookup |

P1 through P3 now complete the first three rows without adding generated-code
runtime reachability. P4 is intentionally split at its authority boundary.
The code server implements the first prerequisite: exact generation records,
complete-transaction receipts, and one retained unissued seal. The service
directory half remains absent. In particular, the construction pairing cannot
query or extract that seal, and no product can bind until C5 selects an
eligible product and the exact literal/material-owner schema exists.
The private consumer validates the unpublished draft into a declared
`TextArtifactDescriptor`, then joins every field to the closed `TextArtifact`
and actual maps. It moves both maps and the final-owner terminal into one outer
`Arc` only after that join and rejects every schema, map, material-digest, or
patched-byte mismatch without returning a partial value. P3 is the first
VM-local authority, but it exposes no generated execution authority.

VM composition provides that authority only for an exact runtime. A generated
expectation is paired with independently observed live code-affecting features
and joined to canonical profile and exact archive bytes from the selected
bundle. It is completed only after the VM's actual capability-gated BIF table
exists. Exact composition gives the shared `Environment` one move-only opaque
service owner as its sole native-text lifetime field. Generic composition, a
dense BIF fingerprint failure, or any inexact runtime dimension constructs no
owner. Nonzero fields make missing and zero limits unrepresentable. Checked
constructors enforce nested byte and reachable count relationships.

The concrete P3 backend preallocates fixed entry and outcome slots and
pre-reserves O(1) provisional-source and exact-artifact indexes through the
selected ceiling. Admission reserves the complete declared count, mapped,
metadata, retained, and transient envelope before the bounded worker constructs
the persistent key or prepared build. Same-source requests join without
blocking and use interpreter fallback while pending. The owner stores a sealed
artifact only after validating its exact worker-produced artifact digest.
Close prevents admission, terminalizes every build, releases waiter and outcome
reservations, and leaves the service `Closing` while a permit can still witness
worker or product lifetime. Consuming close disconnects and joins the worker,
retires those permits, and drops all physical products before term-domain
close. Concurrent VM shutdown callers wait on one condition variable until
that transition completes; unwind publishes completion before resuming. A
retained terminal receipt owns no service, store, worker, artifact,
reservation, or accounting handle.

Per-VM P2 map accounting and separate P3 product accounting cover exact live
mapped and metadata extents from sealed-product creation through final drop.
The observed transient peak is historical build evidence, not live product
memory. Fixed slot vectors record requested payload bytes. Receipt `Arc`
allocations, hash-map buckets, free-slot vectors, allocator rounding, and
container overhead retain bounded counts or capacities but typed-unavailable
byte measurements. P3 therefore does not claim complete physical or RSS
conservation. The request has no production caller, so P3 does not compile or
map beside the legacy hook and exposes no lookup, address, binding,
publication, or invocation route.

One native service construction also creates an opaque, move-only provenance
pair. The concrete backend retains one half and the same VM's code server
consumes the other half exactly once during `Environment` construction. The
pair is not a semantic VM identity and exposes no equality, hash, display,
serialization, store, or query operation. Equal plans in two VMs therefore do
not create interchangeable receipt or generation authority.

P1 owns each map exactly once by value. The loader inventories every allocated
section, requires the exact 64-bit little-endian x86_64 ELF target, accepts
only `.text*` text and `.rodata*` read-only material, and rejects writable,
BSS, TLS, unwind, unknown allocated, named undefined, cross-kind, data, and
unsupported relocation input. A nonzero power-of-two target page bounds every
nonzero power-of-two `sh_addralign`; larger alignments reject. Checked layout
precedes mapping.

P1 packs all text in one offset space and materials in a separate layout.
Before creating or writing a map, it closes the complete local 32-bit
PC-relative plan: checked source-relative `offset + 4` must fit the
definition's code size, the corresponding section-relative end must fit the
source-section extent, and the mapping-relative end must fit the text map.
Only then does it create both maps. Before the first copy or write of any kind,
each actual map base and checked `base + section_offset` must satisfy its page
or section alignment. P1 copies and relocates through checked slices while both
maps are read-write and seals text read-execute and material read-only. Object
bytes, parser state, symbol tables, and layout scratch drop before the draft
can be sealed. Only the sealed `TextArtifact` enters the private outer `Arc`,
and no clone operation reaches either map separately.

P2 requires `mapped = align_up(logical, page)` and
`tail = mapped - logical` for each map, plus the minimal aligned offset for
every section. Its retained heap equation charges canonical manifest and key
allocations, each boxed inventory, the inline descriptor, the private owner,
and any source-map or platform-unwind payload exactly once. Mapped pages are a
separate term. Material and relocation byte counts are classifications within
those maps, not extra allocations.

P1's object plus build-scratch peak and P2's exact known seal-scratch peak are
non-overlapping phases, so the transient peak is their maximum. Opaque parser
and manifest containers, encoder and collection spare capacity, allocator metadata,
reference-count headers, shared observer-scope allocation attribution, RSS,
page tables, and kernel mapping metadata are typed unavailable. They are never
silently excluded from an exact category.

P2's public descriptor exposes identities and checked offsets only and cannot
claim observed physical authority. The private join compares it with immutable
draft facts and actual `TrackedMap` logical and mapped lengths, then
revalidates material digests and patched relocation bytes. No invocation
adapter consumes this artifact. In the current pre-5b era,
`LegacyOwningAbi12` records the typed platform-unwind disposition
`NotRegisteredForProduct`; after 5b that tag is rejection-only. Future
registered unwind tables must be
artifact-owned, registered before leaseability, deregistered after the last
code lease, and destroyed before unmap. Platform unwind state is distinct from
BEAM unwind and statepoint reconstruction.

The C4 A+B artifact-key-v2, manifest-v1, and static catalog-selection work does
not itself prove P1 through P4. P1 and P2 now supply separate inactive evidence.
A linked process-image pointer is not an independently owned artifact and
remains in the current legacy bridge only until 5b makes it nonexecutable.

## Closed execution-product selection

The persistent and runtime selector is a closed typed identity, not a bag of
version tests. Its complete current pre-5b executable set is:

| Product | Executable | Meaning |
| --- | --- | --- |
| `LegacyOwningAbi12` | Yes | Current owning-term path with the native ABI 1.2 contract |

Native ABI major 2 and the `ExecutionWordV1` family are reservations only.
They do not define another row. In particular, C0 does not select an ABI minor,
runtime/code/frame provider tuple, canonical statepoint identity, serialized
tag, or executable combination for them.

Slice 5b leaves the executable set empty and treats `LegacyOwningAbi12` only
as a stale-artifact rejection tag. After C1 and the completed C3 resident
cutover, the initial C5 packet may add one differently named exact product
with a real statepoint verifier and production `RunLease` consumption. It is
initially default-off and receives no product identity, feature activation, or
evidence from the current row.

The product selector has no wildcard, range, inferred default, unknown-as-old,
or `Other` case. A decoder may report an unknown tag, but cannot construct an
executable value from it.

`LegacyOwningAbi12` directly identifies the legacy contract. It does not carry
a fake statepoint fingerprint. The rejection-only
`BackendDataflowAuditPacketV1` compares compiler observations; it does not
certify execution and is not a persistent product dimension. A future
statepoint product remains unrepresentable until the statepoint owner selects
a real canonical fingerprint and runtime verifier. Zero bytes, an empty hash,
an absent optional, or a version-only placeholder is not that identity.

### Product equality and layout-prefix support

Validation has two deliberately separate gates:

1. Producer, key, manifest, text, and runtime select exactly the same
   `NativeExecutionProduct`.
2. Within that product, each manifest `ArtifactAbiRequirements` prefix is
   checked against its concrete runtime, code, or frame `AbiHeader` provider.

The second gate accepts the same major with a provider minor at least as new as
the requested minor, provided size and alignment cover the requested prefix.
It permits one product's compatible layout growth. It cannot admit another
product, including a reserved ABI major or execution-word family.

## Persistent key and runtime admission axes

`artifact-key-v2` is the first persistent key that can identify an executable
product under this contract. `artifact-manifest-v1` remains the manifest
encoding. The manifest embeds the complete key and owns exactly one
`ArtifactAbiRequirements` record. Key-v2 does not duplicate that record or its
runtime/code/frame prefixes.

Persistent axes are VM-neutral facts that may change emitted code or its
immutable execution contract:

- complete raw source identity;
- exact `NativeExecutionProduct`;
- compiler, lowering, target, CPU, and code-generation configuration;
- immutable runtime profile and archive inputs actually consumed by lowering;
- helper and BIF fingerprints actually consumed by generated code; and
- a real canonical statepoint fingerprint when a selected product uses one.

VM identity, committed generation, current or old status, dispatch addresses,
epochs, literal allocation, and binding allocation are runtime binding facts.
They never enter a persistent key.

ADR 0041 is the authority for term representation and storage ownership.
Its `RegionSet`, Fragment, external ownership, and literal-lifetime contracts
are transitive binding and admission gates rather than automatic persistent
axes. The same rule applies to a schema that affects only validation of a
runtime owner. If lowering later embeds any such layout or semantic choice,
the native product and key schema must be reevaluated before publication.

This distinction prevents two opposite errors. Omitting a code-affecting input
would alias incompatible text. Adding every transitive runtime schema to the
key would invalidate VM-neutral text even when generated bytes and immutable
calling semantics are unchanged.

## Artifact classification

Catalog handling uses typed severity. Fallback is valid for an unavailable or
inapplicable optimization. It is not valid for a build that claims to contain
the exact current product but contradicts itself.

| Condition | Classification | Result |
| --- | --- | --- |
| No candidate for selected source | Absent | Continue to dynamic native policy or interpreter |
| Key-v1 or another encoding without the exact product | Inactive | Do not apply `AbiHeader` checks; use typed fallback |
| Different product, target, compiler, or runtime fingerprint | Stale or unsupported | Keep compatible VM-neutral evidence if useful; use typed fallback |
| Late result for a replaced or purging generation | Stale binding attempt | Keep compatible text if useful; abandon the open and use current dispatch |
| Exact key-v2/manifest-v1 claim with malformed canonical bytes, digest, graph, material, or inventory | Malformed current product | Fail catalog admission or startup |
| Duplicate exact current catalog, artifact, or definition identity | Ambiguous current authority | Fail catalog admission or startup, even if bytes match |

No fallback case publishes a partial binding. A key-v1 artifact cannot become
executable because its context headers happen to accept ABI 1.2. An exact
current malformed product cannot silently turn a statically selected native
build into a different execution tier.

## Safe code-load and publication sequence

The coordinated load transaction and service binding transaction meet at one
narrow seal/open boundary.

| Phase | Required authority and operation | Failure behavior |
| --- | --- | --- |
| Validate catalog | Decode canonical key-v2 and manifest-v1, classify inactive or stale entries, reject malformed current identities and duplicates | Typed fallback for unavailable products; fatal for contradictory current products |
| Stage code | Resolve source, lower, stage with the non-cloneable candidate token, and run `on_load` as ordinary scheduled work | Abort drops only the candidate; no generation seal or binding exists |
| Prepare VM-neutral text | Under P1 through P3, compile one complete graph into a by-value sealed artifact and admit it to the bounded VM-local store without a VM binding; static selection alone remains legacy evidence | A compile miss, cap refusal, close, validation failure, or reclaim terminal leaves bytecode execution available; no pending candidate becomes callable |
| Commit generation | The code server prevalidates, commits code-server state and NIF bookkeeping, publishes dispatch under `code_server -> modules`, increments module generation, then bumps the code-cache epoch | Any incomplete transaction has no durable committed capability; no service state owns generation lifecycle |
| Seal generation | The code server mints one `CommittedGenerationSeal` only after the complete commit transaction | Source, candidate, service, and artifact identities cannot substitute for the capability |
| Open binding | On a late publication request, the service consumes that exact capability into one non-cloneable `BindingOpen` for its binding directory and route | No open exists for pending, replaced, purging, or retired code; the service cannot change generation status |
| Build unpublished binding | Join exact product text with generation literals, imports, helpers, dispatch state, epochs, and leases outside long-held scheduler locks | Construction failure abandons the open without partial publication |
| Consume open | Revalidate binding table, VM, generation, callable lifecycle, route, product, runtime fingerprints, and provider prefixes, then atomically publish the complete entry/context pair | A stale result may retain text but cannot publish; the token is consumed or abandoned once |
| Execute and purge | Entry consumes production `RunLease`; every active, helper, exit, statepoint, parent, and suspended use owns the required binding lease. Yield returns the run lease before publication, and resume consumes a fresh one. The code server closes generation admission before the service closes the binding and waits for leases | Text retires only after all activation- and continuation-owned binding leases and text leases are gone |

The current implementation reaches only `Seal generation`. Single and batch
load routes prevalidate staged tokens and reserve exact generation records,
container capacity, and complete-batch metadata before opening NIF resource
rows or performing the first interpreter mutation. A precommit failure rolls
back opened resource rows and terminal-aborts every exact offered candidate
after consuming its token, while a stale token cannot remove a newer
candidate. The scheduler retains the receipt under the code-server lock until
dispatch, module generation, and epoch publication complete. Finishing then
moves the already-reserved records into exact current slots without allocating
or partially sealing a batch. Abandonment leaves committed bytecode callable
but native-incapable. Raw commit, lookup, mirror, abort, and failed `on_load`
paths cannot obtain a receipt. Current and old retain separate checked,
nonwrapping lifecycle records even for identical source bytes.

The code-server entry owns the strong prepared record immediately after its
interpreter commit. The receipt retains only a weak one-shot reference. Its
drop and every intervening route change terminalize an unissued record, while
code-server teardown invalidates the weak reference without being pinned by
it. Final sealing compares the exact record allocation and still-prepared
state, so replacement and rollback of the same module allocation cannot form
an ABA path to native authority.

The code-server candidate counter may protect staging before commit. It is not
the durable committed generation seal. Likewise, locating a catalog candidate
by raw source digest is discovery only. Neither operation binds native code to
a VM generation.

`BindingOpen` is intentionally minted late from the exact code-server
capability. Text compilation may finish before or after module commit, but no
compile job or service row reserves publication authority. The final consumer
must observe the exact generation and lifecycle again. This
makes a slow compiler result harmless across reload or purge without holding
code-server or modules locks during compilation.

Current and old generations use separate opens and separate bindings. A local
old-code call retains its old binding. External and dynamic calls resolve the
current generation through ordinary VM dispatch. Sharing one `TextArtifact`
does not merge these paths.

## Current bridge and deletion ledger

C0 gives the current aggregate one name so later code cannot preserve pieces
of it without accounting for them:

```text
LegacyPerHookBindingV1
  = per-hook JitCache
  + CompiledFunction and private ABI 1.2 contexts
  + retained-static per-hook binding
  + PublishedNativeTarget and dispatch publication
  + raw-address and retirement backstops
```

This is a documentation name, not a production type or new compatibility
layer. It remains the only executable product path during the current C4
artifact-selection slice. Slice 5b deletes its production admission and
invocation instead of waiting for the service to cover every route.

| Bridge or ceiling | Current disposition | 5b and native-switch disposition |
| --- | --- | --- |
| `LegacyPerHookBindingV1` | Retain unchanged and classify as default-on `LegacyOwningAbi12` | Slice 5b deletes every production admission and invocation route and leaves only rejection-only artifact identity. After C1, completed C3 with production `RunLease`, and minimum C5, the narrow default-off replacement may open; every excluded route remains structurally interpreter-only. Delete residual bridge source and scaffolding at that native switch rather than converting every route. |
| Artifact-key-v1 executable selection | Typed inactive fallback; it cannot prove the selected persistent product | Key-v2 production, canonical decode, manifest-v1 join, stale fallback, malformed-current, and duplicate-current rejection are active; retain key-v1 prefix classification only for source-addressable fallback |
| Raw source identity used as generation shorthand | Forbid in contracts and new identities | Remove from cache and publication authority after two identical loads in one VM and identical loads in two VMs prove separate bindings while sharing eligible text |
| Per-hook retained static binding | Keep inside the current named bridge | Slice 5b makes it nonexecutable. Later AOT either enters the service with independently owned backing and the new exact product or remains interpreter-only; raw linked text never waits as a legacy fallback. |
| Raw-address registry and retirement graveyard | Keep only as current pre-5b safety backstops | Slice 5b removes their production publishers and consumers. The later native switch deletes residual source after active, yielded, suspended, purge, tracing, deopt, and shutdown lease conservation passes for the service. |

The code-lifetime evidence row is not closed by constructing a `BindingOpen`
type. Evidence exercises ordinary loader publication, reload, purge, tracing,
deoptimization, shutdown, and the exact scheduled local surface admitted by
ADR 0050. External-fun decode, host apply, spawn intent, explicit code
operations, low-level VM and host loading, retained static discovery, and
other excluded routes instead prove that they cannot publish native text and
select the interpreter. The matrix includes:

- distinct current and old bindings over identical bytes;
- identical text candidates loaded into two independent VMs;
- stale compilation finishing after replacement and after purge starts;
- active helper and statepoint leases;
- suspended continuation and same-process parent leases;
- generation and open-identity exhaustion without wrap; and
- exact lease, binding, text, committed-page, reserved-space, and retained
  retired-text conservation.

C1 Slice 5b deletes the bridge's production admission and makes every route
structurally unable to publish native code. After the complete C3 resident
cutover, C5 joins the narrow new binding lease to production statepoint,
execution-word, and consumed-`RunLease` admission. It does not reopen excluded
routes merely to delete legacy source.

A linked retained-static entry cannot use the new transaction until it gains
an independently owned backing that passes P1 and P2. Wrapping its raw address
or process-image slice is not a transition. It remains part of current
`LegacyPerHookBindingV1` only until 5b, then is nonexecutable evidence until a
later conforming AOT object enters the service.

## Boundary with statepoints and term ownership

The native statepoint owner supplies descriptor identity and verification. It
does not bind a descriptor to a VM generation. A running statepoint is always
the join of an artifact-local descriptor identity, an activation-owned
`CodeBindingLease`, and the consumed production `RunLease`; artifact identity
alone cannot recover a generation or execution authority. A suspended
continuation keeps its binding lease but has returned the run lease. Resume
consumes a fresh one.

ADR 0041 remains the sole schema authority for term words and their storage
owners. This contract references those schemas at admission and lease joins.
It neither restates nor amends the term, interpreter, BIF, NIF, ETF, process,
or error boundaries.

The rejection-only compiler audit remains useful before runtime admission. It
can compare live and static compiler observations, but it cannot become a
certificate, statepoint fingerprint, artifact selector, binding input, or
dispatch authority.

## Documentation and activation boundary

The C0 slice selected architecture and deletion evidence. Later C4 slices now
implement `NativeExecutionProduct`, artifact-key-v2, manifest-v1 joining, P1,
P2, the unreachable P3 store, and the code-server generation-seal half of P4.
They do not:

- implement `BindingOpen`, `CodeBinding`, or a service binding directory;
- activate ABI major 2 or an `ExecutionWordV1` native product;
- make the P3 request or a generation-seal consumer production-reachable;
- treat `LegacyOwningAbi12` as eligible for a new binding;
- change a public guide, SDK, or application workflow; or
- alter term or runtime boundary schemas owned by ADR 0041.

Slice 5b first removes legacy execution and leaves an interpreter-only era.
Remaining text ownership, binding, and statepoint production status changes
only after the later C4 proof, completed C3 resident cutover, C5 implementation
and evidence, bridge deletion, and documentation updates required by the
ceiling-removal plan.
