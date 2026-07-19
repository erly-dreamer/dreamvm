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

Checked items are prerequisites already on main. AOT remains paused and
unavailable: no checked prerequisite implies that DREAM can emit, link, bind,
or execute an AOT object. Remaining AOT work resumes only after the Rustler
compatibility and non-AOT boot performance plans have both reached their
completion gates.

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
- [ ] Define the minimum object-consumer projection and binding arena only when
  an emitter can validate all imports; do not publish JIT-private layout as the
  general AOT contract.

### A2 — canonical artifact planning

- [x] Place persistent keys, target descriptions, deterministic symbols, and
  inert descriptors in `dreamvm-native-code`, independent of Cranelift object
  emission.
- [x] Build the canonical value-only per-module plan that closes local-native,
  recursion-SCC, entry-label, fused, tail, and ordinary graph edges without
  confusing catalog visibility with internal-body retention.
- [x] Validate complete persistent source identity and use a fixed artifact
  policy rather than JIT benchmark controls.
- [ ] Define canonical value-only emission recipes for every admitted SCC,
  fused, tail-body, wrapper, and ordinary definition shape. The object adapter
  may consume these recipes but may not rediscover the graph from roles.

### A3 — paused object and assembly path

> **Paused.** These packages remain open after the completed symbol-graph seam.
> The offline introspection note below does not reopen them.

- [ ] Add a `cranelift-object` emitter for baseline x86_64 Linux ELF/PIC and the
  accepted ISA profile, beginning with an explicitly narrow ordinary-leaf
  recipe if necessary.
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
materialization stores, and an indirect validated runtime-helper catalog. JIT
finalization and executable-memory ownership remain in the JIT adapter.

The canonical value-only per-module artifact plan closes both earlier-batch
local graph edges—S3d local-native callees and recursion-SCC non-member
call-outs—as definitions in the same graph. Entry-label edges resolve to their
actual canonical catalog identity, including fused, tail, and ordinary roles;
catalog visibility remains distinct from internal-body retention. Production
planning validates the complete persistent source key, rejects synthetic or
mismatched raw sources, and uses a fixed artifact policy rather than JIT
benchmark controls. Completed CLIF definitions pass through one backend-neutral
definition seam.

This closes the planned symbol-graph prerequisite. Broad object emission still
requires explicit canonical value-only definition recipes for SCC, fused,
tail-body, and wrapper shapes; an adapter may not rediscover those relationships
or infer them from a role. There is no object backend, manifest, static-link
consumer, runtime AOT registry, or AOT product.

The AOT program is paused at this boundary. The phases below remain open and
deferred; the pause does not mark them complete.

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
