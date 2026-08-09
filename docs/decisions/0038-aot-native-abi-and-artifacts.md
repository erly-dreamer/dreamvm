# 0038: AOT native ABI and static artifact contract

Status: Accepted (amended by ADRs 0042, 0044, and 0050)
Date: 2026-07-18

Amended 2026-08-09 by ADR 0050: `LegacyOwningAbi12` is executable only in the
current pre-5b era. Slice 5b removes its owning-term admission and makes all
generated routes interpreter-only; the legacy persistent tag may then exist
only to reject stale artifacts. A replacement product is selected only after
C1, the completed C3 resident cutover with production `RunLease`, and the
initial C5 statepoint packet. It enters through the VM-local artifact and
binding service, is initially default-off, and needs fresh ADR 0009 evidence
and a separate explicit decision before becoming default-on. Later AOT uses
that same exact product and service rather than reviving a linked raw entry.

Amended 2026-08-08: the shared live-JIT/object-AOT compiler contract now
includes one versioned, owned, bounded, rejection-only backend-dataflow audit
packet at the opt-in stopped-boundary observation seam. This amendment changes
no native entry ABI, persistent artifact, or runtime admission.

Amended 2026-08-08 by ADR 0042: executable compatibility now requires exact
closed `NativeExecutionProduct` equality before concrete `AbiHeader` prefix
validation. In the current pre-5b era, `LegacyOwningAbi12` is the only
executable product. Persistent
execution requires artifact-key-v2 with manifest-v1; key-v1 cannot express the
selected product and is inactive for executable selection. This amendment
changes no current code or product activation.

Amended 2026-08-08 by ADR 0044: a VM-neutral `TextArtifact` must own separately
sealed text and material mappings by value after safe loading of one closed
`ObjectModule` product. A linked process-image entry, raw pointer, `JITModule`,
or backend arena cannot be relabeled as that owner. Static
key-v2/manifest-v1 classification remains valid evidence, but retained-static
execution stays in the current legacy bridge only until 5b. It becomes
nonexecutable evidence after 5b and may execute later only by gaining a
conforming backing for the newly selected product and entering ADR 0050's
service. This amendment changes no current code or product activation.

Relates to: ADR 0005 (scope before dependents), ADR 0008 (BEAM
compatibility), ADR 0009 and 0024 (the native-execution unsafe boundary), ADR
0032 (`dreamvm build` assembly and trust), and ADR 0034 (scheduler-owned code
load transactions).

## Context

DREAM's Cranelift JIT already lowered validated `DreamModule` regions when this
decision was accepted, but its product was deliberately process-local. One
scheduler hook owned one `JITModule`; generated code embedded addresses of
pinned terms, lookup tables, the live code-load epoch, dispatch slots, and Rust
shims. Its entry originally received a separate call-scoped shim context.
Replacing `JITModule` with `ObjectModule` would emit an object, but that object
would still contain addresses from the compiler process and would not be a
reusable build artifact.

Build-time AOT needs a durable boundary before compiler and runtime code can
depend on it. The boundary must preserve hot-code loading, interpreter deopt,
tracing, per-VM isolation, and the safe opt-out build. It must also distinguish
the exact `.beam` generation being compiled: module/function/arity is not a
generation identity, and old and current code can execute concurrently after
one code-load epoch transition.

The first implementation slice establishes only backend-neutral vocabulary.
It does not emit, link, register, or execute an object and therefore does not
make AOT a user-visible capability.

## Decision

### One owner for BEAM source identity

`dreamvm-loader` remains the sole owner of `RawBeamSha256` and
`BeamSourceIdentity`. `dreamvm-native-code` depends on those types directly;
it does not copy, wrap, relocate, or convenience-re-export them.

Only `BeamSourceIdentity::RawBeam` may produce a persistent artifact key.
`Synthetic` identifies a module for which no canonical source byte stream
exists and is rejected. Runtime caches use a separate typed, process-local
generation identity for synthetic modules. Clones preserve that identity and
fresh constructions receive a new one; it is never serialized and is not part
of the AOT artifact contract.

### Versioned two-context native entry

The durable generated-function contract is conceptually:

```text
unsafe extern "C" fn(
    frame: *mut NativeFrame,
    code: *const CodeCtx,
) -> u64
```

`NativeFrame`, `RuntimeCtx`, and `CodeCtx` are opaque across this crate's ABI
boundary. Every concrete layout starts with the common `AbiHeader`, whose
magic, context kind, major/minor version, total size, and alignment are checked
before a binding is used. A major version mismatch is incompatible; a provider
with the same major and at least the requested minor version may satisfy the
request when its size and alignment also cover the requested prefix.

Their ownership is distinct:

- `NativeFrame` is call-scoped and carries mutable register, reduction,
  unwind, process-service, and continuation scratch.
- `RuntimeCtx` is stable for one VM/scheduler-hook binding lifetime and carries
  runtime services, helper bindings, and the live code epoch.
- `CodeCtx` is immutable and belongs to one exact module generation. It points
  at its `RuntimeCtx` and supplies materialized literals, tables, and artifact
  imports.

Call-scoped state must not be hidden in either reusable context. A cross-module
target is an immutable pair of native entry and generation-specific `CodeCtx`;
publication must make the pair visible atomically rather than updating entry
and context independently.

The header rule negotiates a concrete layout prefix only after the producer,
artifact, and runtime have selected the exact same execution product. A
same-major, newer-minor, larger provider cannot make a different product
compatible. Native ABI major 2 and `ExecutionWordV1` are reserved by ADR 0042,
but this decision selects no exact provider tuple or executable encoding for
them.

The foundation crate describes this contract and the opaque pointer types. It
does not define the concrete runtime layouts yet: those fields must be derived
while replacing every embedded process address in the existing lowering, not
guessed ahead of that audit.

### Stable helper identity, not Rust symbol names

Generated code selects runtime operations by a stable `HelperOrdinal` and
`HelperSignatureId`. The ordinal names one ABI operation; the signature ID
names its complete calling convention and value layout. The runtime binds
them through a versioned table reachable from `RuntimeCtx`, and generated code
calls indirectly. The initial catalog is version 1.0 with 69 explicit semantic
ordinals and one complete five-word-to-one-word signature ID. Runtime binding
rejects a mismatched version, short table, wrong dense ordinal, wrong signature,
or null address before publishing a code context; the hot call path only loads
the prevalidated address.

The existing JIT shim names are implementation details and do not become the
artifact ABI. Cranelift-generated libcalls must be explicitly allowlisted and
recorded by the object manifest before object emission ships.

### Deterministic artifact-local function symbols

Every persistent local definition is identified by the complete artifact-key
digest, a BEAM entry label, and a typed native-definition role. The fixed-width
hexadecimal linker encoding is portable ASCII and injective; it never uses MFA
or atom text, emitter inventory/traversal order, an allocation address, or a
process-global counter. A shared fused SCC body uses the minimum entry label in
its member set, so selecting a different requested head or traversal order
cannot change its identity. Synthetic modules cannot construct the persistent
artifact namespace because they have no persistent artifact key.

The JIT has a separate process-unique batch namespace. That namespace permits
recompilation and hot reload in one long-lived `JITModule`, but is adapter
policy and never enters an object, manifest, or cache identity.

### Exact persistent key v1

The current `PersistentArtifactKey` encoding, artifact-key-v1, is constructed
only from a raw BEAM identity and owns all inputs that may alter emitted code
or its runtime contract:

- native ABI, artifact-key/manifest, lowering, helper, dispatch, admission,
  deopt, continuation, and cost-lowering schema versions;
- compiler backend name and exact version plus its ordered shared flags;
- target triple, object format, endianness, pointer width, CPU profile, and the
  complete ordered ISA flag input set;
- calling convention, relocation and code models, frame-pointer policy,
  unwind policy, and per-function-section policy;
- the supported OTP release, assembled runtime profile, and exact ordered
  runtime-archive SHA-256 identities;
- ordered runtime features and capabilities; and
- helper-table and BIF-inventory ABI fingerprints.

Artifact-key-v1 has one canonical length-prefixed binary encoding and a SHA-256
digest over those bytes. Sets and maps are stored in ordered collections before
encoding. Serializable key types contain values only: no native entry, pointer,
`usize`, epoch address, dispatch-slot address, or allocation identity is
representable.

Instruction reduction costs are currently constants in some JIT lowering, so
the cost-lowering schema is an artifact-key-v1 dimension. Costs obtained
dynamically from the runtime BIF/NIF table remain runtime provenance rather
than artifact-key input unless a later compiler starts embedding their values.

ADR 0042 replaces executable persistent selection with artifact-key-v2 while
retaining manifest-v1. Key-v2 replaces the old independent product and
native-ABI selection with one sealed `NativeExecutionProduct` identity; it does
not add that identity beside the old selectors. The manifest-v1
`ArtifactAbiRequirements` remains a concrete runtime/code/frame layout-prefix
requirement only. It neither selects a product nor appears in key-v2. Only
VM-neutral inputs that can change emitted code or its immutable runtime contract
are persistent axes. ADR 0041's `RegionSet`, Fragment, external ownership, and
literal-lifetime schemas remain transitive runtime admission gates unless later
lowering embeds one of them, at which point the key and product must be
reevaluated. Key-v1 artifacts remain inspectable evidence but cannot establish
executable compatibility by passing their ABI headers.

### Target support starts narrow

The first supported artifact target is deterministic baseline
`x86_64-unknown-linux-gnu`, ELF, little-endian, 64-bit. A `native` CPU profile
and every other target produce a typed unsupported-target result until their
feature detection, link, relocation, and execution tests exist. The canonical
baseline initially permits no explicit ISA override; even a baseline profile
with a nonempty ISA flag set is representable and keyed but returns a typed
unsupported result. The exact compiler version plus target triple determines
the backend's default baseline. The key types can represent other profiles now
so cache entries cannot alias, but representation is not a support claim.

When AOT object emission lands it uses PIC suitable for the generated Rust
executable, preserves frame pointers, and keeps non-colocated libcalls. The JIT
may retain its arena-local non-PIC policy. The two products share lowering,
not necessarily identical machine bytes.

### Static objects, not a dynamic loader

The initial artifact is a deterministic per-module relocatable object and a
versioned manifest. Generated `dreamvm build` glue will retain and register the
linked catalog so archive dead stripping cannot silently remove it. Executable
text has executable lifetime; each runtime hook binds immutable `CodeCtx`
instances for the exact committed module generations it can execute.

Objects and archives are build inputs, not application-ZIP resources. Runtime
`.so`/`dlopen` sidecars are not part of the initial design: they would add a new
unsafe loader and trust boundary, platform code-signing and relocation policy,
and unload hazards while frames or function pointers remain live. A future
dynamic-loader proposal requires its own ADR and concrete deployment trigger.

ADR 0044 also forbids treating a linked address as independently owned text.
The linked catalog can prove exact source, product, manifest, symbol, and
process-image lifetime, but it cannot produce a `TextArtifact` by wrapping the
address or an executable slice. The first selected artifact mapping is loaded
from one closed `ObjectModule` product into separate text and material maps
through safe APIs. A later retained-static backing must own its mapping and
satisfy the same closed-relocation, ledger, unwind, lease, and reclaim contract
without introducing an implicit runtime loader.

The foundation exposes only a safe, inert descriptor for statically linked
entry catalogs. It does not submit inventory records or call an entry; those
actions land with the first linker and runtime consumers.

### Code loading and parked state

The code server continues to own BEAM current/old/pending generations, and the
scheduler continues to own committed dispatch publication. A staged
`on_load` candidate must not become AOT-eligible before its transaction
commits. Old and current raw-BEAM identities may both remain bound while frames
of both generations are live.

Raw-BEAM identity is source provenance, not a VM generation. The durable
generation seal exists only after the scheduler completes code-server commit,
dispatch registration, the module-generation increment, and the code-cache
epoch bump. Current and old generations receive separate VM-local bindings
even when they share source bytes and immutable text. Native publication uses
the later one-shot binding-open protocol selected by ADR 0042.

Parked `NativeRecursionContinuation` values contain no process-heap term words.
They retain scalar logical state, a `Vec<usize>` continuation stack, and exact
module and site `Arc`s, but not a native entry or `CodeCtx`. The current
`UnwoundFrame` is a separate term-bearing reconstruction carrier whose
`Vec<Term>` remains rooted until it moves back into interpreter storage. Slice
5b replaces that owning carrier with exact execution-word roots or a canonical
Fragment; no post-5b product may retain it. After invalidation a
parked continuation can bind the exact artifact again or materialize
interpreter state. Any future design that stores a native pointer in parked
state must also retain its binding arena and extend purge scanning before it
can land.

### Crate and unsafe boundary

`dreamvm-native-code` is a layer-5, synchronous, backend-neutral crate. It may
depend on `dreamvm-loader`, but has no Cranelift, interpreter, scheduler,
code-server, object-emission, async-runtime, or dynamic-loader dependency.

The crate contains no unsafe block and never invokes native code. The unsafe
entry type accurately states the caller's obligation. Execution, raw
frame/context access, and helper calls remain within
`dreamvm-jit-cranelift/unsafe-jit` in the current pre-5b product, whose safe
opt-out and evidence obligations remain governed by ADRs 0009 and 0024. Slice
5b ends that product's default-on execution. A replacement invocation kernel
uses a specifically named default-off unsafe boundary with fresh ADR 0009
evidence; object construction itself is safe and does not justify another
unsafe feature.

The inactive mapping construction selected by ADR 0044 remains in
`dreamvm-jit-cranelift`, but uses safe `ObjectModule`, object-inspection, and
mapping APIs and adds no unsafe feature. The safe key, manifest, ledger, and
unwind-disposition values remain in this crate and contain no executable
address. A later invocation or publication boundary remains governed by ADRs
0009, 0024, and its own activation decision.

### Shared rejection-only statepoint observation

Before runtime statepoint admission, the live JIT and object AOT share one
versioned stopped-boundary diagnostic. `dreamvm-native-statepoint` owns the V1
backend-dataflow audit packet and its interpretation. `dreamvm-jit-cranelift`
joins that owned packet to either product through the opt-in current-native
observation builder after exact `CompilerExecutionIr` binding.

The packet owns canonical source and subsite identities, sparse logical roots,
structural and memory counters, and one typed rejection. Its producer retains
the existing deterministic work and allocator-visible capacity bounds. It
cannot contain a schema certificate, executable pointer, runtime binding,
artifact registration, cache or dispatch authority, or admission result. An
unexpected verifier acceptance is converted to rejection and the transient
certificate is dropped.

Live and static machine definitions may differ by target policy and placement.
For one exact execution overlay, their attached audit packet must use the same
packet version and report the same source identity, sites, roots, counters, and
rejection. Normal compiler entry points remain outside this observation path.
The packet is not serialized into the object manifest and is not a persistent
artifact-key dimension because it cannot affect emitted code or selection.
Changing it to influence lowering, publication, or admission requires a new
decision about artifact identity and compatibility.

This decision keeps runtime statepoint admission closed. It changes no native
entry ABI, unsafe-execution authority, code-loading transaction, or AOT product
support claim.

### Documentation classification

This ADR, the crate scope document, and the crate's maintainer-facing rustdoc
are internal architecture documentation. No current user guide or CLI help may
claim AOT support until a generated executable demonstrably emits, links,
registers, selects, invalidates, and executes an artifact with differential
coverage.

When that workflow exists, its public task guide will live at
`docs/guides/aot-and-startup.md` and will be linked from the public guide index
and deployment material. Until then, those files are deliberately unchanged.

## Implementation sequence

1. Land this ADR, the `dreamvm-native-code` scope, and the safe ABI/key
   vocabulary.
2. Make Cranelift emission generic over `cranelift_module::Module` while
   leaving JIT finalization and pointer extraction in a JIT adapter.
3. Replace embedded literals, table addresses, epochs, dispatch slots, and
   helper addresses with context-relative identities. Keep VM-neutral body
   reuse separate from the generation-specific binding selected by ADR 0042.
   The address removal is implemented in the legacy bridge; the replacement
   binding is C4 work.
4. Add deterministic `cranelift-object` emission and object/manifest
   inspection tests.
5. Link and retain artifacts through generated `dreamvm build` crates.
6. Bind only committed exact generations and add reload, purge, `on_load`,
   multi-VM, deopt, tracing, and reproducibility coverage before enabling AOT.

Step 2 is implemented internally. Signatures, imports, native declarations,
wrappers, ordinary region bodies, recursion SCC bodies, fused bodies, and the
list-filter specialization all operate on `cranelift_module::Module`. The
`JITModule` adapter alone owns builder symbol registration, arena memory,
panic-isolated finalization, executable-pointer extraction, compiler poison,
dispatch publication, and unsafe invocation. This is a structural seam only:
there is no `ObjectModule` dependency or artifact product yet, and the JIT
still emits the same Cranelift IR through the same declaration order.

The runtime-key half of step 3 is also implemented. JIT cache, hotness,
interpreter-only, and deopt state use exact raw source identity or a
process-local synthetic discriminator. Identical complete raw inputs can share
because the native entry retains its exact runtime binding and receives the
executing module pointer at invocation; different raw inputs and independently
constructed synthetic modules cannot alias. Old and current generations can
coexist in one post-reload epoch. Only the exact live module-table generation
may populate the MFA dispatch slot, and retirement compare-clears only the
pointer it owns, so old activity cannot erase or replace current dispatch.

That implemented cache identity is part of the `LegacyPerHookBindingV1`
bridge named by ADR 0042. A raw source identity remains VM-neutral and does not
become a committed generation identity. C4 replaces the bridge with separate
late-opened bindings for current and old generations, including when their raw
bytes are identical; it may still share a compatible `TextArtifact` between
those bindings.

The address-removal audit for step 3 is now exact:

- one typed immutable store per emitted body owns `Term` literals, select
  tables, operand-encoding vectors, and bit-syntax command vectors. Lowering
  records stable first-encounter ordinals and generated code loads the runtime
  address projection through `CodeCtx`; nested flagged literal encodings remain
  typed runtime material rather than serialized Rust layouts;
- cross-module epoch and dispatch-slot allocation addresses no longer appear
  in emitted code: the JIT binds private ABI-headed runtime/code contexts
  through the direct code-context argument, with deterministic slot ordinals
  and owner-retained epochs/slots. This proves rebinding without freezing the
  private JIT context fields as a public Rust layout;
- all generated runtime calls, including the specialized list-filter path, use
  the explicit 69-operation helper catalog. `JitRuntimeCtx` points at a
  process-lifetime table validated once at binding construction; generated
  code loads the prevalidated address by ordinal and calls indirectly. Private
  shim symbols and helper addresses do not enter Cranelift imports or text;
  structural tests audit every catalog operation and reject a symbol-import
  route. The unselectable process-exit timeout shim, step tag, and decoder are
  deleted. Its two former 64-bit frame words remain zeroed ABI-reserved padding
  until `LegacyOwningAbi12` is deleted, preserving the exact 272-byte frame and
  every later field offset without exposing timeout authority;
- the private `JitFrame`, `JitCodeCtx`, and `JitRuntimeCtx` layouts are
  ABI-headed; binding construction validates reusable contexts and invocation
  uses the opaque `NativeFrame`/`CodeCtx` entry pair directly. Call-scoped BIF,
  module, unwind, continuation, and process services live in the frame rather
  than a reusable context. The material/local-callee table extension is native
  ABI 1.1, and the helper table advances it to 1.2: the full layout satisfies an
  older compatible prefix requirement, while new code rejects an older or
  truncated context; and
- same-module call-outs can retain `FuncId`s from earlier JIT batches in one
  long-lived module namespace. Their direct text relocations are paired with
  the callee's exact context through deterministic binding tables. Two-phase
  binding groups close SCC member links without `Arc` cycles and give wrappers,
  fused bodies, and resumed bodies the precise store they execute against.

Deterministic artifact-local definition names now derive from the exact
artifact digest, entry label, and typed role; JIT recompilation uses a separate
process-unique batch namespace. All SCC member, fused, and wrapper/body edges
are declared together. The artifact symbol graph now closes the two paths that
remain cross-batch in the live JIT: an S3d native callee compiled before its
head and a recursion SCC's non-member native call-out compiled before the SCC.
Both are definitions in the same canonical per-module artifact plan, never
manifest imports. A context edge resolves an entry label through the plan's
canonical catalog identity, so it points at the actual callable role (for
example a fused or tail entry), not an assumed ordinary-entry role.

Artifact planning is value-only and independent of live JIT ownership. It
orders roots and SCC members canonically, deduplicates definitions by typed
identity, classifies runtime catalog entries separately from internal bodies,
and validates that every local context edge names a closed definition. Its
admission policy is fixed to the versioned artifact policy; the JIT's
benchmark-only environment controls cannot change a persistent graph. No
production plan can be built from a digest alone: it retains the complete
`PersistentArtifactKey` and rejects synthetic modules or an exact raw-source
mismatch before planning. No object backend, manifest product, or runtime
registry is added by this step.
The object-consumer projection now consumes this closed plan rather than
rediscovering definitions from JIT compilation order. It remains private to
the Cranelift adapter and carries only stable identities, symbols,
catalog-versus-internal linkage, calling conventions, recipes, and dense local
context ordinals. A module-emitter-owned binding arena declares the complete
graph before resolving those ordinals; transient Cranelift function IDs never
become persistent or native-ABI vocabulary.

Each planned definition now carries an explicit value-only emission recipe.
The recipe records ordinary or list-filter-specialized lowering, canonical SCC
member order and selected entry, standard or tail calling convention, fused
body shape, and wrapper-to-body relationships. Root-order and shared-CLIF tests
prove canonical recipe topology and confirm matching live-compiler definition
counts for the initial graph shapes. They do not yet prove recipe-to-lowering
semantic parity. The object adapter must consume the recipe rather than rerun
recursion analysis or reconstruct a lowering shape from the role discriminant;
the artifact plan remains the single definition-graph authority.

Completed CLIF is accepted only when its own function identity and signature
match the arena and every external function declaration resolves to an
explicitly bound namespace-zero local definition with the exact signature and
relocation metadata. Runtime helpers remain indirect table calls. The initial
libcall allowlist is empty; foreign namespaces, libcalls, test names, and known
symbols fail closed. This validation is deliberately before object emission.
The first deliberately narrow object adapter now consumes an ordinary entry
recipe with no BEAM call edges, local contexts, or serialized runtime
materials. It admits only the exact baseline compiler, target, and codegen
policy, emits ELF/PIC through `cranelift-object`, then parses the finished
relocatable bytes. Exact artifact symbol/linkage and normalized ELF fields must
match; every nonempty undefined symbol and every relocation fails closed for
this first leaf product. Repeated real-fixture emission proves byte-for-byte
determinism, and a constructed machine import proves the post-codegen
relocation check catches imports that can arise after completed CLIF. Complete
per-module objects and manifests are the next implementation slice; any
internal-relocation allowlist widens only with a definition shape that needs
one and focused link evidence.

## Consequences

- JIT and AOT can share one lowering implementation without making
  `JITModule` or process addresses part of a durable ABI.
- Exact source and compiler/runtime fingerprints make stale artifact reuse a
  typed cache miss rather than silent wrong code.
- Exact current key-v2/manifest-v1 corruption or duplicate identity is a fatal
  catalog error, while absent, stale, inactive, and unsupported products use
  typed non-native fallback without partial binding.
- The ABI deliberately gains version fields and indirect helper calls. That
  costs some implementation work and possibly a small call overhead, but it
  makes statically compiled code bindable across VM instances and module
  generations.
- Target support and dynamic loading remain narrow and honest.
- Static registration does not establish independent text ownership. The
  retained-static route remains in current `LegacyPerHookBindingV1` only until
  5b, then becomes nonexecutable. A later conforming backing enters the same
  VM-local service as JIT text under the newly selected product.
- Shared statepoint diagnostics can compare live and object compiler products
  without making rejection evidence executable or persistent.
- The foundation crate is useful before object emission as the one place where
  later compiler, builder, and runtime consumers meet; it does not advertise a
  runnable feature by itself.
