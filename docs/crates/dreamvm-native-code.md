# dreamvm-native-code

The [build-time AOT plan](../plans/aot.md) records the completed private product
boundary and the conditions for reopening public support. This scope remains
authoritative for the crate's contract.
The selected
[native execution contract](../design/native/native-execution-contract.md)
defines the executable-product and generation-binding join. This crate now
implements its closed product, persistent key, catalog-classification, and
opaque VM-local service-lifetime vocabulary. Concrete storage and compilation
remain backend concerns, while later VM-local binding authorities remain
outside this slice. One service construction now also splits a private
provenance allocation into move-only backend and code-server halves. That
pairing is not semantic VM identity and exposes no equality, query,
serialization, or reconstruction surface.
[ADR 0044](../decisions/0044-per-artifact-native-text-ownership.md) selects the
safe value-only descriptor joined to the private `TextArtifact` seal while
leaving executable mapping ownership in the Cranelift adapter. This crate now
implements the P2 pointer-free declared schema and closed-graph validator. The
descriptor is not physical authority; the private adapter owns the concrete
map-bearing artifact. The checked P3 composition input, exact finalized
runtime identity, evidence-backed fixed pre-build declarations, selected
VM-local limits, and checked aggregate reservation arithmetic feed an opaque
move-only service owner. The concrete Cranelift P3 store remains private to
its backend. This crate exposes only stateless per-VM construction, immutable
finalized plan facts, and one-way close. It exposes no store, key, artifact,
address, binding, publication, invocation, or backend query. The code server's
P4 generation-seal prerequisite now consumes the one-shot construction grant;
the P4 service directory and binding-open protocol remain absent, and public
AOT status is unchanged.

Runtime candidate classification recognizes the historical `LegacyOwningAbi12`
tag and returns `LegacyProductUnavailable` before provider or linked-entry
resolution. [ADR 0053](../decisions/0053-execution-word-integer-native-product.md)
selects `ExecutionWordIntegerAbi20` with a distinct persistent-key branch that
requires actual reconstruction and provider-layout fingerprints. The legacy
constructor cannot create that branch, and strict decoding rejects truncated
or retagged legacy inputs. Selection does not open runtime execution: the
complete service binding and production RunLease invocation remain gated.
Canonical key and manifest inspection remain passive validation surfaces.

[ADR 0054](../decisions/0054-scoped-term-control-native-product.md) selects a
separate `ScopedTermControlAbi30` inspection branch. Its mandatory plan and
layout commitments cannot be read through integer accessors. The manifest
requires the exact same-source entry, body and operation thunk, one entry
call and the complete body-to-thunk call inventory, without material or
external targets. Its runtime, code and frame prefixes require the actual
40, 32 and 40 byte layouts with eight-byte alignment. Passive decoding cannot
prove fingerprint provenance; the actual producer must join its emitted
plan, layout and complete object before service admission. This metadata
boundary grants no invocation or default feature forwarding. The scoped
bridge and its publication qualification remain separate activation gates.

[ADR 0056](../decisions/0056-complete-borrowed-native-loops.md) selects a
separate `BorrowedNativeLoopAbi34` identity with product tag 7 and definition
roles 18 through 20. The persistent key requires plan and emitted-layout
commitments. Its manifest admits only one catalog entry, one loop body and one
canonical CallExt boundary with the exact local call graph. This identity is
available only to the owning JIT crate's direct default-off feature; it adds no
facade forwarding, diagnostic roles, or runtime activation. Fixed prefix
geometries are 56, 48 and 264 bytes, each aligned to eight bytes, from the
actual runtime, code and frame prefixes. The manifest enforces those values;
the producer and loader still bind the emitted layout commitment to the actual
types and function signatures.

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

`dreamvm-native-code` is the backend-neutral contract between native-code
producers, static build assembly, and runtime binding. It owns versioned opaque
layout vocabulary, stable helper identifiers, deterministic persistent
artifact keys and artifact-local function symbols, the initial target-support
decision, the deterministic per-module object-manifest format, and inert
descriptors for statically linked entries, embedded manifests, and exact
material blobs. It also owns the opt-in filesystem boundary for canonical
per-definition diagnostic sidecars. It does not compile, publish, or execute
native code.

## Scope

- `AbiHeader`, version/layout requirements, and compatibility errors for
  versioned native contexts.
- Passive historical layout requirements. Callable entry, frame, context, and
  entry/context target types are absent.
- Typed `NativeHelper` operations with explicit persistent ordinals, one pinned
  calling-signature ID and the append-only catalog version. Object inspection
  uses these scalar identities without runtime helper addresses or bindings.
- `NativeExecutionProduct` and `PersistentArtifactKey`, including the exact
  value-only artifact-key-v2 dimensions, canonical binary encoding and strict
  decoder, runtime-archive identities, and digest.
- `VmNativeTextPlanExpectation`, `PartialRuntimeIdentity`,
  `VmNativeTextPlanInput`, and `VmNativeTextPlan` for retaining a generated
  expectation alongside independently observed live features, binding profile
  and archive facts from the selected runtime bundle, then joining actual VM
  capabilities, helper ABI, and callable BIF ABI. Runtime mismatch is typed and
  yields no plan. Nonzero limit fields make missing and zero values
  unrepresentable, checked cross-capacity relationships reject inconsistent
  or unreachable counts, and exact composition retains the selected production
  envelope. Sequential corpus evidence supports the byte bounds; build and
  waiter counts are conservative admission policy rather than measured facts.
  Per-artifact object, map, metadata, retained, and transient declarations are
  checked against distinct aggregate ceilings. `VmNativeTextReservation`
  proves count and byte admission before a build, replacement of conservative
  declarations with retained actuals, and exact terminal release without
  allocating or becoming store state.
- `NativeCodeServiceFactory` and move-only `NativeCodeServiceOwner` form the
  lower-layer composition and lifetime boundary. The cloneable factory carries
  stateless construction policy only. Each build creates one independent
  backend lifetime, while the owner retains only immutable plan facts and a
  one-way close capability. Its fail-safe drop closes once and reveals no
  concrete backend surface. The same build creates an unforgeable paired
  construction witness. The backend receives one move-only half and the owner
  can surrender the other half exactly once to its VM's code server. Neither
  half is cloneable, comparable, inspectable, or usable as a store operation.
- `ArtifactManifest`, its exact versioned canonical encoding, bounded strict
  decoder, finished-object identity, runtime ABI requirements, complete closed
  definition graph, dense catalog ordinals, rejected BEAM entries, typed
  serialized-material identities and deterministic data symbols, and
  normalized artifact-local relocations. The material-kind inventory includes
  pointer-free module-value and module-select coordinate blobs. It classifies
  their bytes without storing a runtime term, module owner, or executable
  address; the producing backend owns their payload codec and exact activated
  binding.
- `TextArtifactDescriptor` and its private-field value records: canonical
  manifest and separately boxed canonical key bytes, artifact, object, and ABI
  values, dense source-section, definition, material, and relocation ordinals,
  checked source-section and mapping-relative offsets, exact declared map,
  retained, and transient byte ledgers, typed absent source maps, typed
  platform-unwind disposition, and the complete unavailable physical-cost
  inventory. The schema contains no executable address or mapping owner and
  cannot prove that a declared map exists.
- Explicit version-1 rejection of undefined external imports. Runtime helpers
  remain indirect table calls, and no libcall allowlist exists yet.
- `NativeFunctionIdentity`, `NativeFunctionRole`, and
  `ArtifactFunctionSymbol`: typed declaration identity and deterministic,
  portable linker names for definitions inside one exact artifact.
- An independently versioned diagnostic identity and source-attribution
  vocabulary plus a bounded canonical diagnostic-record codec shared by native
  producers and maintainer tools. Definition records retain typed lowering
  recipes, source sites, semantic decisions, content-addressed CLIF and machine
  evidence, placement, ranges, and relocations with exact backend encodings.
  Every durable record embeds an exact producer contract so an inspector can
  recover compiler, target, codegen, runtime, capability, and ABI provenance.
  An optional persistent artifact key names only the static comparison
  contract. It never claims to have produced live JIT bytes. Rejection records
  retain a typed product, phase, and reason. Diagnostic records do not extend
  the runtime ABI or object manifest.
- `NativeDiagnosticDirectory`, deterministic `.ndg` filenames, and typed
  storage errors for opt-in sidecar publication. Opening never creates a path;
  explicit creation is separate. A completed same-directory temporary file is
  synced and atomically hard-linked under its final create-new name. Identical
  retries are idempotent, while a different payload or non-file at the same
  exact identity fails closed without replacing it.
- `NativeLiveCodeIndex`, an inert run-local address map for offline profile
  attribution. It binds each finalized live-JIT range to the existing exact
  diagnostic definition and producer identities, a fresh capture epoch, and a
  half-open code lifetime. Canonical construction rejects invalid ranges,
  duplicate entries, and simultaneously live overlaps while permitting safe
  address reuse after retirement. It performs no publication or persistence.
- A nondefault `test-observability` exact-site runtime observer for focused
  maintainer probes. Its ephemeral selector reuses the diagnostic definition
  and source-location identities, admits one process-wide RAII owner, and
  aggregates route and phase events across scheduler threads. It changes no
  persisted diagnostic encoding, runtime ABI, dispatch decision, or default
  build path. Its snapshot is a dynamic execution denominator: definition
  entry attempts, outcomes, and selected runtime phases must not be added to
  static emitted-callsite counts from a compiler diagnostic.
- Typed rejection of `BeamSourceIdentity::Synthetic` for persistent artifacts;
  `RawBeamSha256` remains owned by `dreamvm-loader` and is referenced directly.
- Target representation and a typed support result for the initial baseline
  x86_64 Linux ELF profile.
- A host-detected CPU profile names the detector and carries its complete
  effective ISA flags without fabricating a CPU model. This is diagnostic
  producer vocabulary only for now; the initial static target support decision
  rejects it.
- Safe, inert static entry, material, and catalog descriptors plus a
  deterministic manifest-to-linker-symbol projection, including one canonical
  generated catalog root per artifact. Validation decodes the embedded
  canonical manifest and requires the exact artifact digest, catalog entry
  identities and dense order, and every material definition, ordinal, length,
  and digest before returning a validated registration value. No process-wide
  registry is installed by this crate. Early envelope and key-prefix
  classification keeps key-v1 and unsupported-product candidates
  source-addressable without inspecting their remaining bytes. Recognized
  historical key-v2 products return `LegacyProductUnavailable` before provider
  or entry resolution. Complete manifest, digest, and inventory validation
  remains available for passive inspection.

## Historical product and artifact classification

ADR 0042 assigns this crate the backend-neutral vocabulary for the closed
`NativeExecutionProduct` and artifact-key-v2. That vocabulary, its typed
catalog classification, and the VM-neutral P2 descriptor schema are
implemented here. The lower-layer opaque P3 lifetime boundary is implemented,
and the Cranelift backend privately owns the concrete store. Binding-open and
production text reachability remain continuation work. The construction-only
pairing retained by the backend and code server supplies provenance for the
implemented generation-seal prerequisite without creating a service request.

- `LegacyOwningAbi12` is recognizable historical metadata. Native ABI major 2 and
  `ExecutionWordV1` are reservations without an exact minor, provider-layout,
  statepoint, serialized, or executable tuple.
- Runtime classification rejects the historical product before concrete
  `AbiHeader` prefix validation. Passive prefix checks preserve historical
  layout compatibility without granting execution authority.
- Product discriminators 4 through 6 remain unrecognized, while tag 7 names
  only the accepted ABI 3.4 borrowed-loop product. Manifest role codes 12
  through 17 remain unknown; roles 18 through 20 belong only to its closed
  entry/body/CallExt graph.
- Artifact-key-v2 carries the exact product once. Manifest-v1 embeds the
  complete key and remains the sole owner of one `ArtifactAbiRequirements`
  record; the key does not duplicate runtime/code/frame prefix requirements.
- The rejection-only statepoint audit is not a canonical statepoint
  fingerprint. No zero, empty, optional, or sentinel placeholder enters the
  product or key.
- ADR 0041's term-storage owners are transitive runtime admission gates, not
  persistent axes unless later lowering makes one code-affecting.
- Key-v1, stale, inactive, unsupported-product, target, compiler, codegen, and
  runtime-fingerprint candidates use fixed-size typed `CandidateFallback`
  reasons. Malformed or duplicate artifacts claiming the exact current
  key-v2/manifest-v1 product fail catalog validation.

This crate owns none of `CommittedGenerationSeal`, `BindingOpen`,
`CodeBinding`, or their VM-local identities. It supplies value-only product,
key, manifest, and descriptor inputs to their runtime owners.

## Selected text-artifact value contract

ADR 0044 assigns this crate the safe contract for canonical
`TextArtifact` identity, checked definition and text or material offsets, the
exact mapping and relocation ledger, and typed platform-unwind disposition.
These are value and validation types only. They contain no mapping base,
integer address, raw pointer, function pointer, executable slice, object
parser, mapping handle, registration guard, or invocation operation.

The safe closed-object loader, unpublished artifact draft, concrete by-value
text and material map owner, and map-bearing P3 store remain private to
`dreamvm-jit-cranelift`. The scheduler's shared `Environment` retains exactly
one lower-layer opaque owner, not a separate plan and backend handle. It may
clone only that owner's immutable finalized plan facts for diagnostics. This
crate therefore acquires no scheduler, Cranelift, object-parser, mapping, or
dispatch dependency.

The declared ledger validates local definitions by checked offsets. The
private historical-product inspection loader accepts only exact same-artifact text
targets and rejects external, cross-kind, data, section-target, and unknown
relocations. Each admitted field records its source-relative offset and width;
its checked field end must fit the source definition's `code_size`, the
source-section extent, and the mapping-relative text-map extent. The ledger
records target page size, requested and verified section alignments, content
and aligned logical bytes, minimal page-rounded mapped extents, padding, final
protections, canonical descriptor and key payloads, boxed inventories, source
maps, materials, relocations, both inline owners, P1 and P2 scratch peaks, and
typed cache, pipeline, and platform-unwind dispositions.

Each map requires `mapped = align_up(logical, page)` and
`tail = mapped - logical`. Each section starts at the checked minimal
`align_up(previous_end, alignment)`, so neither a spare page nor an interior
gap can be declared as required storage. Retained heap accounting charges the
canonical manifest and duplicated canonical key allocations, every boxed
section, definition, material, and relocation inventory, the inline
descriptor, and the private owner payload. The retained total adds those heap
bytes to mapped pages exactly once. Material payload and relocation-field
bytes classify content already inside the maps and are never added again.

The transient equation is phase-aware. P1 is temporary object plus peak build
scratch. P2 separately charges the exact known manifest and fact owners,
boxed draft-fact payloads, and temporary inventory owners. The reported peak
is the larger phase, not their sum. Opaque parser and manifest-container allocations,
encoder or collection spare capacity, allocator metadata, reference-count
headers, shared observer-scope allocation attribution, RSS, page tables, and
kernel mapping metadata are typed unavailable rather than silently omitted.
Source maps are typed absent and the only
initial platform-unwind state is `NotRegisteredForProduct`, both with zero
payload.

`TextArtifactDescriptor` validates these declarations but owns no physical
evidence. The concrete JIT consumer must compare every declared map and
coordinate with immutable draft facts and actual tracked-map lengths, then
revalidate material digests and patched relocation bytes before constructing
the private outer `Arc<TextArtifact>`. A private JIT-only budget observation
may copy these ledger values before dropping that owner. Such a copy is
diagnostic data, not physical ownership, and this crate still exports no store
or observation route. The JIT crate's non-default xtask-only adapter exposes
that pointer-free copy, not this crate's private artifact authority.

## Out of scope

### Out of domain

- BEAM parsing and source identity. `dreamvm-loader` is their canonical owner.
- IR lowering, Cranelift construction, object emission, and executable-memory
  ownership. These belong to `dreamvm-jit-cranelift` and later backend adapters.
  A future safe ledger in this crate does not own or expose the mapped bytes.
- Module current/old/pending state, code-load transactions, artifact selection,
  and purge. These belong to the code server, scheduler, and execution tier.
- Application archives and generated-project assembly. `dreamvm-build` and the
  CLI own those workflows.
- Runtime dynamic-library loading. A new loader/trust boundary requires a
  separate ADR; this crate describes statically linked entries only.
- Public SDK or CLI configuration. This is an internal contract crate, not an
  application author surface.

### Deferred (with engineering reason)

- Public concrete `RuntimeCtx`, `CodeCtx`, and `NativeFrame` fields remain
  opaque historical ABI vocabulary. Object inspection retains private layout
  evidence and provider-prefix validation. The retired two-pointer entry and
  helper binding path provide no runtime invocation authority. A replacement
  generated product needs its own exact layout and binding contract; historical
  ABI 1.2 metadata does not authorize ABI major 2 or `ExecutionWordV1`.
- Object builds construct and retain this crate's inert descriptors under
  dead stripping. Passive validation reconciles their BIF and material
  inventories; runtime classification returns the typed historical-product
  refusal. This crate owns no registry, publisher, or execution path.
- The ADR 0044 declared ledger becomes lifetime authority only when the
  private JIT consumer joins it to the P1 by-value map owner. A stand-alone
  `TextArtifactDescriptor` grants no executable or lifetime authority. A
  linked raw entry cannot construct the concrete artifact.
- Targets beyond baseline x86_64 Linux ELF wait for the corresponding
  Cranelift architecture feature plus link, relocation, and execution coverage.
- Material serialization bytes remain producer-owned. The manifest records
  their typed dense ordinals, exact lengths, and SHA-256 identities without
  freezing a backend's in-memory Rust layout. The object emitter must define
  and validate the canonical per-kind serialization before emitting a material
  record.

## Definition of done

- The common ABI header has pinned `repr(C)` layout and tested version
  negotiation.
- Opaque context/frame pointers and the native entry/target contract are
  nameable without a Cranelift dependency or unsafe invocation.
- Helper identifiers have pinned transparent representations; all 70 current
  semantic operations have explicit discriminants and audit order, and table
  validation rejects incompatible versions, short tables, wrong ordinals or
  signatures, and null addresses during passive artifact inspection.
- The helper ABI has one canonical fingerprint over its version, dense
  ordinals, and signature identifiers. Function addresses and Rust symbol
  names never participate.
- The current artifact-key-v2 accepts raw BEAM identity, rejects Synthetic
  identity, names exactly `LegacyOwningAbi12`, and canonically covers every
  code-, target-, runtime-, and cost-relevant dimension. ABI provider-prefix
  requirements remain solely in manifest-v1.
- Canonical encoding and digest tests are insensitive to map/set insertion
  order and allocation addresses, and sensitive to target/ISA changes.
- A manifest retains the complete persistent key and binds it to the exact
  object byte length and SHA-256, the required runtime/code/frame ABI prefixes,
  the current helper table, every native definition and local-context edge,
  dense typed material identities, rejected entries, and every normalized
  local relocation.
- Context bindings and machine relocations are distinct inventories. Context
  bindings describe the complete dense runtime table available to generated
  code, including conservative SCC members that one definition may not call.
  Relocations describe actual final-object call sites. Every relocation must
  target a declared binding, but a binding need not fabricate a relocation.
- Manifest construction assigns catalog ordinals from canonical definition
  order. Decode rejects schema disagreement, nonzero reserved fields, unknown
  tags, noncanonical order, duplicates, dangling graph edges, invalid ABI
  requirements, invalid relocation sites, external imports, over-limit input,
  truncation, and trailing bytes.
- Artifact-local symbols use the complete artifact digest, BEAM entry label,
  and typed definition role. They are injective fixed-ASCII encodings and do
  not depend on atom text, inventory/traversal order, allocation addresses, or
  a process-global counter. A shared fused SCC body uses its minimum member
  entry label, not the requested head, as its order-independent identity.
- Unsupported target profiles return structured reasons during emission.
- Static registration classification leaves source-addressable key-v1 and
  unsupported-product tails untouched. Every exact-key dimension is compared
  with one complete selected provider tuple, and stale values collapse to a
  fixed-size dimension kind rather than retaining decoded strings, maps, or
  sets. After exact product and dimension equality, classification checks the
  manifest's runtime, code, and frame prefix requirements against concrete
  provider headers before visibility. It rejects malformed, digest-invalid,
  inventory-invalid, or duplicate exact-current claims.
- Canonical keys distinguish baseline, explicitly named native CPU, and
  host-detected feature profiles. The host-detected form round-trips its named
  detector and effective ISA flags but remains outside static target support.
- Static catalog plans and descriptors are passive values. Plans project
  validated catalog definitions and typed materials to canonical symbols,
  definition identities, and dense ordinals. Descriptors carry the embedded
  canonical manifest and linked material slices; validation rejects malformed,
  incomplete, or reordered entry and material inventories. Classification
  rejects stale provider dimensions before a validated registration becomes
  visible. This crate contains no global registry, generation publisher, or
  execution path.
- The feature-gated runtime observer admits at most one exact selector and
  masks mismatched nested scopes before restoring their parent. Dropping its
  RAII owner disables outstanding scopes and releases the slot. Feature-off
  recording and scope hooks are no-ops, while installation fails loud instead
  of silently claiming evidence.
- Diagnostic identities join matched raw-BEAM definitions across AOT and JIT
  by exact source, entry label, and role while retaining MFA only for human
  navigation. Synthetic live-JIT definitions remain explicitly non-durable.
  Dense definition-local IDs join Cranelift source locations to a table of
  exact BEAM offsets or compiler-generated semantic categories. Cranelift's
  unattributed value remains reserved rather than being mislabeled.
- The diagnostic codec accepts durable raw-BEAM records only. It has its own
  magic, schema and encoding versions, little-endian canonical form, hard
  decode bounds, canonical producer provenance with a neutral SHA-256
  fingerprint, optional canonical artifact-key comparison, and content hashes.
  Decode rejects unknown tags, nonzero reserved fields, synthetic persistence,
  producer/backend/source disagreement, comparison/source disagreement,
  and a missing or digest-mismatched static comparison key. Producer dimensions
  record the effective backend configuration for both products and may differ
  from the comparison key's canonical inputs when that key implies pinned
  defaults. Those differences remain visible rather than changing artifact
  identity. Decode also rejects noncanonical recipes and navigation, sparse
  source tables, invalid machine ranges and relocations, missing exact backend
  relocation kinds, dangling type-fact references, evidence hash mismatches,
  truncation, and trailing bytes.
- Schema 1 records Cranelift's exact `frame_to_fp_offset` and requires an empty
  Cranelift stackslot inventory. A producer that observes a stackslot rejects
  capture or upgrades the schema rather than silently discarding evidence.
- A finalized live address is optional navigation evidence within the captured
  product. It is excluded from canonical CLIF and semantic-decision comparison
  so address-space layout randomization and code-arena placement cannot create
  false AOT/JIT differences.
- The live-code index requires one nonzero run epoch shared with sampled
  events. It canonically orders entries and rejects null, empty, overflowing,
  duplicate, or simultaneously ambiguous ranges. Half-open lifetimes permit
  reload to reuse an address only after the previous definition retires, and
  lookup rejects a different run epoch rather than joining by address alone.
- Diagnostic filenames use fixed ASCII identity components: schema version,
  exact raw-BEAM digest, live or static product, exact producer fingerprint,
  static artifact or optional live comparison digest, entry label, and native
  role for definitions. Rejections use a distinct role-free prefix because
  schema 1 carries no rejection role. Names are bounded below common
  filesystem component limits and never include MFA text, paths, addresses,
  or traversal order.
- The diagnostic directory writer admits only canonical records within the
  strict decoder's default complete-record bound. One final file contains one
  canonical record. Atomic create-new publication never exposes partial bytes;
  an existing byte-identical file is a successful retry, and an identity
  collision with different bytes is a typed error. On the baseline Linux
  filesystem contract, the writer removes its temporary link and fsyncs the
  directory before reporting creation. A byte-identical retry repeats that
  directory sync, so a caller can recover after a post-link sync failure.
- The maintainer-only `cargo xtask inspect-native-code` command consumes one
  strict record through this crate's decoder. It requires the exact entry
  label and native role, plus the artifact or comparison digest whenever one
  is present, before rendering navigation, provenance, lowering evidence, and
  x86_64 GNU/Linux disassembly. Rejection records in schema 1 have no native
  role and therefore cannot satisfy that exact-definition selector.
- The layer checker and workspace gate pass.

## Performance budget

- Workload: one canonical-key encode and SHA-256 at artifact lookup/build
  boundaries. Opt-in diagnostic persistence additionally encodes and syncs one
  bounded record outside scheduler dispatch.
- Budget: linear in the bounded strings, flags, features, and capabilities in
  the key. Default builds inline runtime observation hooks to no-ops. Focused
  `test-observability` builds may perform relaxed atomic recording in scheduler
  dispatch and are route evidence, not performance measurement subjects.
- Live-code index construction and its initial linear lookup are offline
  diagnostic work. The first profile consumer must measure actual entry and
  sample counts before adding a derived range-partitioned accelerator; that
  accelerator must not change run, diagnostic, range, or lifetime identity.
- The exact-site runtime observer can prove actual entry and outcome counts and
  the phases already represented by its selected probe. It does not wrap the
  complete helper catalog, so generic dynamic helper invocation counts remain
  unavailable rather than being inferred from static callsites.
- Benchmarks: no benchmark is required before the first cache/build consumer.
  That consumer must measure lookup overhead if it moves key construction onto
  a runtime path.
- The private text-artifact budget observation is an offline evidence path. It
  adds no work to key construction, lookup, scheduler dispatch, or normal
  artifact emission. The xtask corpus command now measures representative
  populations. The explicit conservative-envelope decision is retained as
  inert VM composition state, with no store or runtime behavior.

## Test strategy

- Real fixtures: parse a committed `.beam` fixture through `dreamvm-loader` to
  obtain the canonical raw identity used by key tests.
- Layout tests: pin ABI header, identifier, and target descriptor sizes,
  alignment, and field offsets.
- Determinism tests: pin canonical bytes/digest and prove ordered inputs are
  insertion-order independent.
- Manifest tests: round-trip a real-fixture-derived key; prove constructor
  order independence, dense catalog ordinals, object and material integrity
  checks, closed local bindings, fallback-entry separation, relocation-free
  dense bindings, unbound-relocation rejection, and relocation bounds.
- Static registration tests: decode the embedded manifest, accept the exact
  projected entry and material inventories, and reject wrong artifact,
  entry count, entry order, dense entry ordinal, material location, or material
  bytes before publication.
- Codec-negative tests: reject damaged magic/version/flags, unknown tags,
  noncanonical inventories, incompatible ABI records, excessive counts,
  truncation, and trailing bytes. Large in-limit counts on truncated input do
  not preallocate their declared collection capacity.
- Symbol tests: reproduce exact names, distinguish every current declaration
  role and unusual exports, and prove shared-SCC identity is permutation
  independent.
- Diagnostic tests: prove matched AOT/JIT definitions share one durable join
  identity, synthetic definitions do not, and dense Cranelift source IDs
  resolve BEAM versus compiler-generated origins without aliasing. Round-trip
  full live and static definition records plus rejection records, then damage
  every header, ordering, bound, attribution, and content-address axis that the
  strict decoder protects.
- Runtime-observer tests: prove exact definition and call-site matching,
  mismatched nested-scope masking and restoration, single-owner busy behavior,
  cross-thread relaxed aggregation, complete reset, and disabled outstanding
  scopes after RAII teardown.
- Diagnostic storage tests: pin deterministic filesystem-safe names, keep
  definition and rejection namespaces distinct, require explicit directory
  creation, accept identical retries, reject conflicting identity payloads,
  and prove invalid input or conflicts publish no partial file.
- Live-code index tests: reject invalid address and lifetime bounds, static or
  synthetic diagnostic identities, producer/source disagreement, duplicates,
  and simultaneous address overlap. Prove canonical ordering, boundary-safe
  retirement, address reuse after reload, and loud cross-run lookup failure.
- Negative tests: reject Synthetic persistence and every unsupported initial
  target/profile.
- Differential tests against C BEAM: not applicable because this crate neither
  interprets BEAM operations nor executes native code. The consuming execution
  tier retains ADR 0008 obligations.

## Runtime stance

Synchronous. Filesystem I/O is confined to an explicitly opened or created
`NativeDiagnosticDirectory`; ordinary value construction and decoding remain
sans-I/O. The crate performs no async work, global registration, native
invocation, object loading, or executable-memory management.

### Exact service provenance join

The actual backend witness now prepares a move-only
`NativeCodeGenerationJoinRequest`. The code-server witness consumes that
request through `join_backend_request`, privately comparing the original
construction provenance. Foreign service refusal returns the same request.
The same closed operation can be repeated at late generation admission without
allocating or cloning the request. No equality, hash, identity query, raw seal,
product, semantic IR or invocation authority is exposed. Service close remains
the concrete backend's admission responsibility. This seam supplies provenance
for the code server's exact one-shot generation claim; it creates no service
binding directory or artifact owner.

### Selected integer product identity

ADR 0053 selects `ExecutionWordIntegerAbi20`, product discriminant 2 and ABI
2.0, independently from gated invocation. Artifact-key v2 keeps historical
product bytes unchanged. Its selected integer branch requires reconstruction
and provider-layout fingerprints immediately after the product tag, before the
existing schema inputs. A private closed input enum distinguishes this branch
from the historical product, which has no such fingerprint fields. The typed
integer constructor requires both commitments; the ordinary constructor refuses
the selected product. Strict decoding consumes both full fields and refuses
missing or truncated commitments. Concrete producer admission must recompute
both from actual emitted statepoints and selected physical prefixes.

The selected manifest branch appends distinct integer-entry and integer-body
roles while preserving historical role meanings and encodings. It requires one
catalog System V entry, one internal System V body at the same source label,
exact selected prefixes and one entry-to-body local 32-bit x86 relocation.
Historical manifests refuse these new roles. The concrete producer recomputes
layout identity from the actual prefix types and emitted signature/exit
contract; manifest declarations remain subject to the safe physical loader.


The sealed text descriptor admits the selected integer manifest with its
closed required reconstruction and layout key fields. Its full manifest,
placement, inventory and physical ledger validations remain required. A
selected descriptor grants physical artifact ownership only, with generation
binding and scheduled execution admitted separately by their owners.

Binding directory and per-generation control payloads use checked retained
metadata reservation and release operations. These operations add no map,
artifact entry, build permit, generation identity or execution authority. They
apply the existing metadata and total retained-byte ceilings and preserve typed
limit and arithmetic refusal. The backend separately bounds binding slots and
retains each actual control reservation through its final owner.

### Direct runtime plan construction

A directly assembled VM retains its actual bundle profile, archive digests and
compiled backend features as `PartialRuntimeIdentity`. The same plan input
joins capabilities and helper/BIF fingerprints only after the original VM
table is finalized. Generated applications separately retain their expected
identity and still refuse any exact mismatch. Live construction grants no
artifact, binding, executable address or peak-memory qualification; it selects
the existing checked admission envelope.
