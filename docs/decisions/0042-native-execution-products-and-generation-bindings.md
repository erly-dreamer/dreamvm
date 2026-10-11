# 0042: Native execution products and generation bindings

Status: Accepted (amended by ADRs 0044, 0050, 0053 and 0054)
Date: 2026-08-08

ADRs 0053 and 0054 select distinct execution-word integer and scoped
term-control products with exact source and provider-layout commitments.
ADR 0054's 2026-10-11 amendment adds
`ScopedTermControlCounterLoopAbi31`, discriminator 4 and ABI 3.1, with
domain-separated plan and layout fingerprints. ABI 2.0 and ABI 3.0 meanings
remain exact. All products retain the original service and generation
authorities; separate invocation and performance gates do not grant historical
products admission.

Amended 2026-08-09 by ADR 0050: one VM-local `NativeCodeService` becomes the
sole P3 artifact store and P4 binding-directory owner. The code server retains
generation lifecycle and each exact module/literal owner, while activations
and continuations own outstanding binding leases. Production binding follows
C1, the completed C3 resident
cutover with production `RunLease`, and an initial C5 packet that selects an
exact execution-word-safe product and minimum local-region statepoint and
yield contract. The surface is committed-generation scheduled local `Call`,
`CallOnly`, collapsed `CallLast`, and same-binding fused recursion; other
routes select the interpreter. `LegacyOwningAbi12` is rejection-only after 5b
and is deleted with residual legacy lifetime scaffolding at the later native
switch. The replacement product is initially default-off and inherits no ADR
0024 activation evidence.

Amended 2026-08-08 by ADR 0044: `TextArtifact` now has selected by-value
ownership of separate sealed text and material maps produced by a safe closed
`ObjectModule` loader, an exact mapping and relocation ledger, a typed
platform-unwind disposition, and a bounded non-evicting VM-local store before
the generation seal and binding-open join. The selected replacement remains
inactive, adds no unsafe feature, and inherits no ADR 0024 execution evidence
or activation.

Amends: ADR 0024 (`unsafe-jit` default), ADR 0034 (scheduler-owned code-load
transactions), and ADR 0038 (native ABI and persistent artifacts).

Relates to: ADR 0009 (unsafe performance paths), ADR 0032 (native assembly),
ADR 0041 (execution-word and term-ownership schemas), and the
[native execution contract](../design/native/native-execution-contract.md).

## Context

DREAM has several compatibility checks that answer different questions. A raw
BEAM digest identifies source bytes. A persistent artifact key identifies a
VM-neutral compiler product. `AbiHeader` checks whether one concrete runtime
provider covers a requested layout prefix. A code-server generation identifies
one successful load in one VM. A `CodeBinding` owns helpers, dispatch state,
and epochs while leasing that generation's exact code-server-owned literal
owner and compatible text.

Those identities cannot substitute for one another. In particular, the
current native ABI 1.2 prefix rule does not prove compatibility with a future
execution-word ABI, and identical source bytes loaded twice do not name one
module generation. Treating either check as a broad compatibility range would
permit generated code to execute against a product it was not compiled for.

The current artifact-key encoding also predates an atomic execution-product
identity. It can carry several schema versions, but it cannot prove that the
producer and consumer selected the same closed combination. Runtime
statepoint admission is not open, and its rejection-only compiler audit is not
a canonical statepoint fingerprint.

The architecture ceiling-removal program needs these distinctions closed
before it changes native text ownership or publication. This decision selects
the contract only. It does not implement a new key, open generated execution
for migrated terms, or activate an AOT product.

## Decision

### One closed execution product

`NativeExecutionProduct` is a closed typed identity. In the current pre-5b
era, the only executable product is:

```text
LegacyOwningAbi12
```

This name atomically denotes the current owning-term native path and its ABI
1.2 contract. It is not reconstructed by independently accepting a term
family, ABI major, ABI minor, provider layout, or statepoint value. Unknown
product tags, wildcard products, compatibility ranges, and an `Other` variant
are not admitted.

Native ABI major 2 and the `ExecutionWordV1` family are reserved names. They
are not executable `NativeExecutionProduct` variants. No exact ABI minor,
runtime/code/frame provider versions, statepoint identity, serializable tuple,
or persistent discriminant is selected for them. A later ADR must close that
whole combination before any producer, key, manifest, binding, or runtime may
represent it as executable.

`LegacyOwningAbi12` has no fabricated statepoint fingerprint. The absence of a
production statepoint descriptor is part of the atomic legacy product, not a
zero, empty digest, `None`, or sentinel fingerprint. The current
rejection-only backend-dataflow audit packet is diagnostic evidence and cannot
fill that role. A future product that depends on production statepoints must
carry a real canonical identity selected with its verifier and runtime
binding.

### Product equality precedes provider layout checks

Executable selection first requires exact `NativeExecutionProduct` equality.
Only after that equality succeeds may the existing `AbiHeader` rule validate
a concrete provider:

- magic and context kind match;
- major version matches;
- the provider minor is at least the requested minor; and
- provider size and alignment cover the requested prefix.

This is layout-prefix support inside one exact product. It is not product
negotiation. A provider from another product cannot satisfy a consumer merely
because its header has a familiar major, a higher minor, or a larger layout.

ADR 0024's default-on evidence therefore certifies only
`LegacyOwningAbi12`. It does not authorize ABI major 2, `ExecutionWordV1`, or
any replacement unsafe boundary. Such a replacement requires fresh ADR 0009
evidence before a default or admission decision.

### Artifact key v2 with manifest v1

The first persistent encoding that may establish executable product identity
is `artifact-key-v2`. Its canonical value includes exactly one closed
`NativeExecutionProduct` discriminant plus the VM-neutral inputs that can alter
emitted code or its immutable runtime contract:

- exact raw source identity;
- exact execution product;
- compiler, lowering, target, CPU, and code-generation inputs;
- immutable runtime and archive provenance that affects the product; and
- actual helper, BIF, and future canonical statepoint fingerprints used by
  lowering.

The list remains closed and value-only. A new code-affecting input requires a
key-schema change or a new closed product rather than a default value.

`artifact-manifest-v1` remains the manifest encoding. It contains the complete
key-v2 value and one `ArtifactAbiRequirements` record. The key does not copy
that record or repeat its runtime/code/frame prefix requirements. Exact product
equality and the manifest's concrete provider-prefix checks remain distinct
validation stages.

ADR 0041 owns term representation and storage schemas. `RegionSet`, Fragment,
external ownership, and literal-lifetime requirements are transitive runtime
admission gates. They do not automatically become persistent product axes.
If later lowering embeds one of their layouts or semantics into generated
text, the product and key are reevaluated before that code executes.

An artifact-key-v1 entry cannot express the selected product identity. It is
therefore absent, stale, or inactive for executable selection under this
contract, even if its embedded ABI headers would otherwise pass. It may remain
inspectable or serve as compiler evidence, but it cannot be grandfathered into
key-v2 execution.

### Source, text, generation, and binding identities remain separate

`RawBeamSha256` and `BeamSourceIdentity::RawBeam` are VM-neutral source
identity. They may find reusable analysis or text candidates. They are never a
VM module-generation identity.

`PersistentArtifactKey` and `TextArtifact` are VM-neutral compiler-product and
text identities. A conforming `TextArtifact` owns its text and optional
material maps by value after object, parser, and layout scratch have been
retired; every admitted local text relocation closes in its exact ledger.
Compatible generations may share an artifact lease, but that sharing does not
share literals, dispatch, epochs, or purge authority. The first store is
VM-local, so cross-VM physical sharing remains later work even when identities
match.

Every successful load transaction mints a distinct VM-local committed
generation identity. Loading identical bytes twice in one VM creates distinct
generations. Loading them in two VMs also creates distinct generations. A
current generation and its old predecessor receive separate generation
binding owners even when compatible artifacts share a `TextArtifact`. One
generation owner consumes the code server's sole one-shot admission grant.
That owner may serve multiple exact artifact views for the same generation,
such as products selected by distinct function heads or product keys. Each
view retains that owner and its own exact artifact, packet, and definition.
Different generations never share an owner, even when their source and text
bytes are identical.

`CodeBinding` view identity is minted within one binding table from that
table, the VM, exact committed generation owner, and one exact artifact
publication identity. It is not derived from source or artifact digests. An
artifact-local definition or statepoint identity is meaningful at runtime
only when paired with a lease on that exact view.

### The full scheduler transaction creates the seal

A staged candidate, successful `on_load`, code-server commit, or raw source
match alone cannot authorize native binding. A durable
`CommittedGenerationSeal` exists only after the complete scheduler-owned
publication transaction succeeds:

1. prevalidation and staged-token checks succeed;
2. code-server commit and generation-owned NIF bookkeeping complete;
3. scheduler dispatch registration completes while the code-server lock is
   retained;
4. the VM module-generation increment completes; and
5. the code-cache epoch bump completes.

The existing `code_server -> modules` lock order remains in force. NIF
bookkeeping stays inside code-server commit before the modules lock is taken.
Failure before the final step leaves no durable seal. Candidate identities and
source digests cannot be promoted into one.

### Binding opens late and publishes once

Native publication requires a non-cloneable `BindingOpen` for each exact
artifact view. The service mints it in its binding directory only on request
carrying the code server's exact capability for a sealed callable current or
open-old generation. The first view reserves separate owner and view metadata
before consuming the sole generation grant. Later views reserve their own
metadata and revalidate the retained admission against the exact callable,
paired service, and current or open-old route under the original code-server
lock. They do not issue another generation grant or keep a lifecycle mirror.
Each open binds one directory, VM, committed generation owner, lifecycle
state, product, packet, definition, publication route, and open identity
without transferring generation lifecycle to the service.

The token is one-shot. Consumption either publishes one complete unpublished
artifact view atomically or abandons the open. Text compilation and immutable
artifact validation may happen outside scheduler locks, but each view
publication validates the exact table, VM, generation, lifecycle, route,
product, packet, definition, and runtime fingerprints. A late result for a
replaced, purging, or retired generation may retain compatible VM-neutral
text; it cannot publish a view. The retained generation admission keeps its
callable reference weak, so idle views do not delay soft purge. Every active
or suspended activation retains its exact view, text, generation owner, and
separate callable lease through quiescence.

No raw pointer, raw address registry, module name, source digest, artifact
digest, or current-code lookup can mint or reconstruct `BindingOpen`.

### Text ownership precedes generation publication

ADR 0044 orders the remaining C4 work into four non-collapsible packets:

1. P1 safely loads the exact current section and relocation subset from one
   closed object into separate text and material maps. Before creating or
   writing a map, it bounds each relocation field against its source
   definition's `code_size`, source-section extent, and mapping-relative
   text-map extent. Before the first copy or write of any kind, it validates
   each actual map base against the target page alignment and every checked
   `base + section_offset` address against its section alignment. It relocates
   while read-write, seals the maps read-execute and read-only, retires object
   scratch, and proves failure cleanup and real OS reclaim.
2. P2 seals a VM-neutral closed graph with exact mapping, definition,
   material, target-page, alignment, padding, protection, relocation,
   descriptor, source-map, scratch-peak, cache, pipeline, and platform-unwind
   accounting and no public raw pointers.
3. P3 retains sealed artifacts in one bounded, non-evicting store rooted once
   per VM and shared by all of that VM's schedulers.
4. P4 accepts the code server's exact committed-generation capability. The
   service mints and consumes a late `BindingOpen` keyed by that capability and
   publishes a complete exact-generation `CodeBinding` once.

The current C4 A+B product/key/manifest classification and static catalog
selection precede this sequence and prove none of the four packets. No packet
may use the capability from a later packet to repair an earlier lifetime gap.

### Artifact failures have typed severity

Artifact selection distinguishes ordinary unavailability from a broken claim
about the current executable contract:

- absent, stale, inactive, unsupported-product, unsupported-target, and
  runtime-fingerprint mismatches are typed non-native fallback;
- key-v1 and other encodings that cannot express the selected product are
  inactive rather than prefix-compatible;
- malformed canonical bytes, digest disagreement, invalid inventory, or
  dangling identity in an artifact claiming exact current key-v2 and
  manifest-v1 compatibility is fatal; and
- duplicate exact current catalog, artifact, or definition identity is fatal,
  even when the duplicate bytes are equal.

Fallback selects dynamic compilation or the interpreter according to the
existing tier policy and leaves no partial binding. Fatal current-product
failure stops catalog admission or startup rather than silently changing the
executable selected by the build.

### Retain one named legacy bridge through C0

The current per-scheduler-hook aggregate of `JitCache`, `CompiledFunction`,
legacy context binding, `PublishedNativeTarget`, retained static binding, and
dispatch publication is named `LegacyPerHookBindingV1` for deletion tracking.
This name is a bridge classification, not a new implementation type.

C0 retains that bridge and changes no executable path. Slice 5b deletes every
production admission and invocation through it, leaving generated execution
interpreter-only. C4 may then prove the replacement store and binding
directory while unreachable. The later ADR 0050 switch deletes residual
bridge source after its exact local surface uses a real late-opened
generation-specific `CodeBinding`; excluded routes remain structurally
interpreter-only rather than waiting for their own service bindings. Evidence
must include reload and purge, current and old code, identical bytes loaded
into distinct generations, two VMs, stale late compilation, active helpers and
statepoints, suspended continuations, and shutdown.

The linked retained-static route remains part of the bridge. Exact static
selection is not a text lease, and a process-image pointer cannot be wrapped as
a `TextArtifact`. Bridge deletion therefore waits for that route to gain an
independently owned backing or become incapable of native publication.

## Consequences

- Exact product equality can no longer be inferred from ABI header
  compatibility or a collection of independently compatible version fields.
- Raw source identity can continue to deduplicate VM-neutral work without
  collapsing VM-local generation or binding identity.
- Persistent executable selection waits for key-v2. Existing key-v1 artifacts
  remain useful as diagnostics and implementation evidence but are not an
  executable compatibility promise.
- Exact key-v2/manifest-v1 selection does not prove P1 through P4. Text becomes
  leaseable only after the by-value map construction and closed artifact seal.
- The code-load transaction gains a precise future handoff to native lifetime
  ownership without extending the code-server registry into a compiler or
  text store.
- ABI major 2 and `ExecutionWordV1` remain deliberately unselected. Their exact
  provider, statepoint, unsafe, and persistence contracts require a later
  decision and evidence packet.
- This is internal architecture documentation. It changes no code, public
  guide, CLI behavior, implementation status, term boundary, or current native
  admission.
