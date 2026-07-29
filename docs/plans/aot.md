# Build-time AOT

## Outcome

DREAM can eventually compile exact BEAM module generations into deterministic
baseline native objects during assembly, retain them in a generated executable,
and bind them only to the matching committed current generation while keeping
bytecode and relocatable IR for compatibility, tracing, and deoptimization.
AOT changes startup and execution cost; it does not change BEAM semantics or
make arbitrary OTP versions interchangeable.

ADR 0038 owns the native ABI, artifact identity, target, and static-link
decision. The [native-code scope](../crates/dreamvm-native-code.md) and
[Cranelift JIT scope](../crates/dreamvm-jit-cranelift.md) own the current
contracts. AOT is internal and unavailable to users until object production,
assembly, binding, and an executable workflow exist.

## Workflow

Checked items are prerequisites already on main. AOT implementation is paused
at the completed internal artifact-emission proof: canonical recipes, the
minimum private object consumer, strict import validation, and one deterministic
ordinary-leaf object are landed. AOT remains unavailable: no checked
prerequisite implies that DREAM can emit a complete module, link, bind, or
execute an AOT object. No unchecked phase below is active; reopening one
requires an explicit portfolio decision and does not implicitly reopen AOT
packaging, runtime registration, or a user-facing workflow.

### A0 — identity and backend-neutral definition seam

- [x] Fix the AOT contract in ADR 0038: exact raw-BEAM identity, baseline native
  target, static linking, bytecode fallback, and no cross-OTP portability claim.
- [x] Define a persistent artifact key and deterministic artifact-local symbols
  that exclude paths, pointers, process state, and JIT namespaces.
- [x] Separate backend-neutral Cranelift declaration, definition, and completed
  CLIF lowering from JIT finalization and executable-memory ownership.
- [x] Add deterministic focused coverage for completed definitions and the
  shared definition seam.

### A1 — native ABI and runtime bindings

- [x] Define and version the two-pointer native entry/context ABI, private
  runtime/code context headers, typed materialization stores, and indirect
  validated helper catalog.
- [x] Bind dispatch slots, material addresses, helpers, and generation lifetime
  through owned context rather than embedding transient VM/JIT addresses in an
  artifact.
- [x] Keep panic containment, epoch/reclamation ownership, and bytecode fallback
  at the existing native dispatch boundary.
- [x] Define the minimum private object-consumer projection and emitter-owned
  binding arena. Stable identities, symbols, calling conventions, linkage
  classification, recipes, and context ordinals remain values; transient
  Cranelift function IDs exist only in the arena. Validate every completed-CLIF
  function identity and local import exactly, with an empty libcall allowlist,
  without publishing JIT-private layout as a general AOT contract.

### A2 — canonical artifact planning

- [x] Place persistent keys, target descriptions, deterministic symbols, and
  inert descriptors in `dreamvm-native-code`, independent of Cranelift object
  emission.
- [x] Build the canonical value-only per-module plan that closes local-native,
  recursion-SCC, entry-label, fused, tail, and ordinary graph edges without
  confusing catalog visibility with internal-body retention.
- [x] Validate complete persistent source identity and use a fixed artifact
  policy rather than JIT benchmark controls.
- [x] Define canonical value-only emission recipes for every admitted SCC,
  fused, tail-body, wrapper, and ordinary definition shape. The object adapter
  must consume these recipes and may not rediscover the graph from roles. The
  recipes name canonical SCC member order, selected entries and bodies, calling
  convention, wrapper targets, and the list-filter specialization selected
  before SCC analysis. Focused tests prove root-order determinism and that the
  recipe graph has the same definition count as shared CLIF lowering.

### A3 — object and assembly path

> **Paused boundary.** The private consumer projection, pre-emission CLIF
> import validation, and narrow ordinary-leaf object proof are complete. If
> this program is explicitly reopened, the next slice widens that proof to the
> complete per-module definition graph and manifest. Static assembly and
> runtime registration remain separate later slices.

- [x] Add a `cranelift-object` emitter for the accepted baseline x86_64 Linux
  ELF/PIC profile. The first deliberately narrow product consumes one ordinary
  entry recipe with no BEAM call edges, local contexts, or serialized runtime
  materials. It preserves frame pointers, disables unwind metadata and
  colocated libcalls, uses per-function sections, validates completed CLIF
  before definition, and then parses the finished relocatable object. Exact
  symbol/linkage, normalized target fields, undefined symbols, and the
  relocation inventory fail closed; the initial leaf product permits no
  imports or relocations. A real `arith.beam` leaf is byte-identical across
  repeated emissions, while a post-lowering machine import relocation is
  rejected.
- [ ] Emit one deterministic object and complete manifest per exact module
  artifact; reject unresolved, private, or incompatible imports.
- [ ] Make generated `dreamvm build` projects compile or copy exact objects,
  link them statically, retain descriptors under dead stripping, and expose
  artifact provenance without runtime-loaded sidecars.
- [ ] Register the retained catalog without publishing stale artifacts and bind
  only the exact committed current module generation through existing dispatch
  slots.
- [ ] Preserve reload, delete, purge, old-code execution, tracing/deopt, and
  typed non-native fallback.

### A4 — paused certification and product decision

- [ ] Differentially prove interpreter/JIT/AOT equivalence across supported
  instructions, errors, reductions, closures, tracing/deopt, reload, old code,
  and concurrent publication.
- [ ] Prove reproducible object, manifest, archive-retention, duplicate-symbol,
  dead-stripping, and exact descriptor-discovery behavior in a generated
  executable.
- [ ] Measure build time, object and executable size, boot-to-ready, faults,
  RSS, instruction counts, and representative workloads before widening
  targets or combining AOT with BootImage/application packaging.
- [ ] Decide whether the evidence justifies a supported public AOT workflow;
  until then keep all user-facing capability claims absent.

## Landed pause boundary

The codebase has an exact raw-source identity, deterministic persistent key and
artifact-local symbols, a versioned two-pointer native entry/context ABI,
backend-neutral Cranelift declaration/definition/lowering, stable typed
materialization stores, an indirect validated runtime-helper catalog, and one
private ordinary-leaf `cranelift-object` proof. JIT finalization and
executable-memory ownership remain in the JIT adapter.

The canonical value-only per-module artifact plan closes both earlier-batch
local graph edges—S3d local-native callees and recursion-SCC non-member
call-outs—as definitions in the same graph. Entry-label edges resolve to their
actual canonical catalog identity, including fused, tail, and ordinary roles;
catalog visibility remains distinct from internal-body retention. Production
planning validates the complete persistent source key, rejects synthetic or
mismatched raw sources, and uses a fixed artifact policy rather than JIT
benchmark controls. Completed CLIF definitions pass through one backend-neutral
definition seam.

Every definition now carries an explicit canonical value-only emission recipe.
Recipes distinguish ordinary and specialized bodies, canonical SCC members and
selected entries, standard versus tail calling convention, fused bodies, and
wrapper-to-body relationships. This closes the definition-recipe prerequisite:
an adapter consumes the recipe and must not rediscover those relationships or
infer them from a role. There is still no complete per-module object, manifest,
static-link consumer, runtime AOT registry, or AOT product.

The private object-consumer projection now retains only those stable values plus
catalog-versus-internal linkage and dense local-context ordinals. A
module-emitter-owned arena declares the complete graph before resolving those
bindings; its Cranelift function IDs never enter the plan or native ABI.
Completed CLIF must identify the bound definition exactly. Every direct import
must resolve through namespace zero to an allowed local binding with the exact
native signature and relocation metadata. Runtime helpers remain indirect
table calls, while libcalls and every other external symbol class fail closed.

The narrow ordinary-leaf adapter consumes that projection without rerunning
graph admission. It accepts only the exact baseline target/compiler/codegen
policy, defines one closed leaf through `ObjectModule`, and rejects runtime
materials until a manifest can represent them. It then parses the finished
ELF rather than trusting completed CLIF alone: the exact artifact symbol and
linkage must be present, every nonempty undefined symbol fails, and the narrow
leaf product's relocation inventory must be empty. This proves the
product-side guard against machine-lowering-introduced libcalls. Complete graph
emission, material serialization, manifests, assembly, registration,
execution, and product work remain open.

If object emission later resumes and completes, the
[AOT/JIT code-generation experiment note](../perf/experiments/aot-jit-codegen-comparison.md)
defines a bounded maintainer use for deterministic artifacts as an offline
introspection surface. That note does not reopen this program or make AOT
available.

## Completion gates

- [ ] Object bytes and manifests depend only on the exact persistent key, accepted
  target, source, IR, and declared imports—not paths, traversal order,
  timestamps, pointers, JIT namespaces, or process state.
- [ ] The static-link path proves archive retention, duplicate handling, dead
  stripping, and exact descriptor discovery in a generated executable.
- [ ] Runtime publication is current-generation-only and stale or incompatible
  artifacts take a typed non-native fallback without corrupting code state.
- [ ] Differential tests preserve BEAM behavior and scheduler accounting; AOT never
  becomes the only representation required to run a module.
- [ ] Public AOT documentation appears only when a supported build-and-run workflow
  exists. Until then, maintainer docs describe it explicitly as internal.
