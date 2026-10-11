# Native execution contract

## Status and outcome

Status: Selected contract. The P1 loader, P2 `TextArtifact` seal, bounded
VM-local P3 store and exact-generation P4 binding directory supply the
execution-word integer default candidate selected by ADR 0053. Ordinary
scheduled execution consumes the production C3 `RunLease` and selected C1
heap and roots. Integrated native acceptance and performance recovery remain
open. The selected P4 contract gives each generation one service-owned
admission owner with exact artifact views beneath it. Current service code
now retains one admission owner and exact artifact views, with later view
attachments revalidated through the code server. This source change and its
multi-view laws are still unqualified pending focused checks and independent
review. The former ABI 3.1 counter-loop product has been deleted after its
bounded whole-row evaluation did not show a useful gain; it has no current
selector or invocation path. Cold observations now retain exact product
identity; their focused laws also await verification. The default scalar
external-caller park and re-entry route exists, but its qualification remains
open under ADR 0053.
ADR 0054 separately selects the scoped term-control product; its source plan
and physical producer are implemented, with actual invocation pending.
The [runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md)
owns the broader convergence gates.

ADR 0050 deletes owning-term native admission and invocation. The historical
tag remains solely for stale-artifact rejection. Neither selected product
inherits the replaced bridge's execution or safety evidence.

The code server owns current and old generation lifecycle and each exact
module/literal owner. The VM-local service owns a binding directory keyed by
exact capabilities received after the code-server commit. The selected
recovery contract retains one admission owner per exact generation and lets
that owner back multiple artifact-specific views. The first view consumes the
sole generation grant; each later view revalidates the retained admission
against the exact callable, paired service and current or open-old route.
Every view leases the code-server literal owner and its exact compatible text,
packet and definition. Activations and continuations own every outstanding
`CodeBindingLease` minted from those entries. Broader route conversion remains
subject to its own source, statepoint and lifecycle qualification; it cannot
restore legacy admission.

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
  -> one-shot generation admission owner
  -> exact-artifact binding open and view
  -> atomic native publication
  -> production RunLease consumption
  -> activation-owned binding lease and purge
```

The arrows describe the required authority transitions. The per-hook execution
bridge is deleted.
[ADR 0053](../../decisions/0053-execution-word-integer-native-product.md) selects
the exact integer product and artifact commitments.
[ADR 0054](../../decisions/0054-scoped-term-control-native-product.md) defines
the distinct scoped term-control product and its pending activation gates.

## Authorities that must not collapse

| Identity or authority | Domain | What it proves | What it cannot prove |
| --- | --- | --- | --- |
| `RawBeamSha256` | VM-neutral | Equality of complete source bytes | A VM load, current or old status, or code lifetime |
| `NativeExecutionProduct` | VM-neutral and closed | Exact generated/runtime semantic product | A concrete loader layout or VM binding |
| `PersistentArtifactKey` | VM-neutral | Exact source, product, compiler, target, and immutable code inputs | A callable generation or successful registration |
| `TextArtifactDescriptor` | VM-neutral declaration | Canonical descriptor and key bytes plus arithmetically closed placements and memory ledger | Physical map existence, bytes, protection, ownership, or lifetime |
| `TextArtifact` | VM-neutral | By-value ownership of immutable text and optional material maps, its closed direct-relocation graph, exact ledger, and typed platform-unwind disposition | Literals, imports, dispatch, epochs, purge state, or a platform registration it does not own |
| `CommittedGenerationSeal` | Code server, one VM load transaction | The complete coordinated load publication committed and the exact code-server-owned generation capability exists | Native text compatibility, a second generation owner, or permission to publish twice |
| Generation binding owner | Service binding directory, one exact code-server capability | Retains the sole move-only generation admission and weak callable identity for that generation | Generation lifecycle, a callable lease while idle, or publication of an artifact view by itself |
| `BindingOpen` | Service binding directory, exact generation owner and route | One late attempt may construct and publish one exact artifact view; the first view creates its owner and consumes the sole generation grant | Generation lifecycle, reuse after publication, replacement, or purge |
| `CodeBinding` view | One service entry keyed by an exact VM generation owner and artifact publication identity | Imports, helpers, dispatch, epochs, and leases on the code-server-owned literal owner and the exact compatible text for that view | Ownership of current or old generation status, literal storage, source equality with another generation, or host-global state |
| `CodeBindingLease` | One activation or continuation | Binding and required text remain alive through that use | Service ownership of the lease, admission of another definition, or generation lifecycle |

Content equality is intentionally weaker than lifetime identity. Two VMs may
have equal source, key, and canonical artifact identities while P3 owns
distinct stores and mapping provenance and their code servers own distinct
generations. One VM may load identical bytes twice and move the first
generation to old in the code server. Current and old retain distinct service
generation owners, each of which may expose exact artifact views that lease
the same compatible text.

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
| P4 | Exact-artifact `CodeBinding` view published beneath one generation owner in the service directory | Code-server-owned committed-generation capability, one sole admission grant per owner, late route revalidation for each additional view, atomic publication, stale-result rejection, and activation- and continuation-owned lease conservation | Service ownership of generation lifecycle or outstanding leases; publication by compile request, digest, address, or current-code lookup |

The code server owns exact generation records, complete-transaction receipts
and the retained committed seal. The selected service owns the binding
directory and one admission owner per exact generation. Its construction
pairing cannot query or extract that seal. An idle admission retains no
callable activation count. Every executable product still needs its own
statepoint and literal/material-owner qualification. The current owner/view
source path is not yet qualified by its focused checks and independent review.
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
conservation. Production integer requests use this sole store and its worker;
no legacy hook compiles or maps beside it. A stored artifact alone grants no
generation binding or invocation authority.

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
revalidates material digests and patched relocation bytes. Invocation requires
the separate exact-generation and original execution loans. The selected
closed products retain typed `NotRegisteredForProduct` platform-unwind
disposition. Future registered unwind tables must be
artifact-owned, registered before leaseability, deregistered after the last
code lease, and destroyed before unmap. Platform unwind state is distinct from
BEAM unwind and statepoint reconstruction.

Artifact-key-v2, manifest-v1 and static catalog selection do not themselves
prove P1 through P4. A linked process-image pointer is not an independently
owned artifact and cannot enter the selected execution service.

## Closed execution-product selection

The persistent and runtime selector is a closed typed identity, not a bag of
version tests. The selected products are:

| Product | Executable | Meaning |
| --- | --- | --- |
| `LegacyOwningAbi12` | No | Historical artifact rejection only |
| `ExecutionWordIntegerAbi20` | Default candidate | Exact Small-only product under ADR 0053 |
| `ScopedTermControlAbi30` | Invocation pending | Distinct scoped term product under ADR 0054, activation remains default-off |

The product selector has no wildcard, range, inferred default, unknown-as-old,
or `Other` case. A decoder may report an unknown tag, but cannot construct an
executable value from it.

`LegacyOwningAbi12` directly identifies the legacy contract. It does not carry
a fake statepoint fingerprint. The rejection-only
`BackendDataflowAuditPacketV1` compares compiler observations; it does not
certify execution and is not a persistent product dimension. Each selected
statepoint product requires its real canonical fingerprint and runtime
verifier. Zero bytes, an empty hash,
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
| Open binding | On the first late publication request, reserve owner and view metadata, then consume the exact capability into one generation owner and a non-cloneable view `BindingOpen`; for each later view, reserve view metadata and revalidate the retained admission against the exact callable, paired service, and current or open-old route under the code-server lock | No owner or view opens for pending, replaced, purging, or retired code; the service cannot change generation status |
| Build unpublished view | Join exact product text with generation literals, imports, helpers, dispatch state, epochs, and leases outside long-held scheduler locks | Construction failure abandons the open without partial publication |
| Consume open | Revalidate binding table, VM, generation owner, callable route, product, runtime fingerprints, and provider prefixes, then atomically publish the complete exact view and its entry/context pair | A stale result may retain text but cannot publish; the token is consumed or abandoned once |
| Execute and purge | Entry consumes production `RunLease`; every active, helper, exit, statepoint, parent, and suspended use owns the required binding lease. Yield returns the run lease before publication, and resume consumes a fresh one. The code server closes generation admission before the service closes the binding and waits for leases | Text retires only after all activation- and continuation-owned binding leases and text leases are gone |

Scheduler-owned native execution acceptance remains open while the new shared
generation-owner and exact artifact-view source path is reviewed. Single and
batch load routes prevalidate staged
tokens and reserve exact generation records, container capacity, and
complete-batch metadata before opening NIF resource rows or performing the
first interpreter mutation. A precommit failure rolls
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

Current and old generations use separate generation owners. Each may have
multiple artifact views, and each local old-code call retains the exact view
for its old generation. External and dynamic calls resolve the current
generation through ordinary VM dispatch. Sharing one `TextArtifact` does not
merge these paths.

## Lifetime and deletion requirements

The owning-term per-hook cache, private ABI 1.2 execution contexts, retained
static binding, raw-address registry and retirement backstops are deleted.
Source history retains their implementation; no selector or fallback may
restore their runtime authority. Artifact-key-v1 classification and the
historical product tag supply typed stale-artifact fallback only.

Raw source equality cannot stand in for generation identity. The selected
service joins actual compatible artifact identity to the code server's exact
current or old generation capability. Broader AOT adoption requires an
independently owned artifact through that same service; raw linked text is
not a legacy fallback.

The code-lifetime evidence row is not closed by constructing a generation
owner or `BindingOpen` type. Evidence exercises ordinary loader publication, reload, purge, tracing,
deoptimization, shutdown, and the exact scheduled local surface admitted by
ADR 0050. External-fun decode, host apply, spawn intent, explicit code
operations, low-level VM and host loading, retained static discovery, and
other excluded routes instead prove that they cannot publish native text and
select the interpreter. The matrix includes:

- distinct current and old generation owners over identical bytes;
- two exact artifact views sharing one generation owner's sole admission;
- identical text candidates loaded into two independent VMs;
- stale compilation finishing after replacement and after purge starts;
- active helper and statepoint leases;
- suspended continuation and same-process parent leases;
- generation and open-identity exhaustion without wrap; and
- exact lease, binding, text, committed-page, reserved-space, and retained
  retired-text conservation.

The selected integer path joins its binding lease to production statepoint,
execution-word and consumed-`RunLease` admission. Every additional product
must qualify that join independently. Deletion of the legacy bridge does not
require reopening excluded execution routes.

A linked retained-static entry cannot use the new transaction until it gains
an independently owned backing that passes P1 and P2. Wrapping its raw address
or process-image slice is not a transition. Historical retained-static
artifacts remain nonexecutable until a conforming AOT object enters the
service.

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

The selected integer default candidate implements actual P1 through P4 and
scheduled invocation. Its broader acceptance remains subject to integrated
correctness and performance recovery. The term-control producer and scoped
consumer do not establish machine execution; ADR 0054 governs their actual
invocation and promotion evidence. Neither product admits the historical
owning-term tag or changes the term schemas owned by ADR 0041.

Public guides, SDKs and application workflows describe current behavior.
Maintainer contracts record candidate qualification and broader convergence
gates without exposing construction history as a user workflow.
