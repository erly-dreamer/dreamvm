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

## Work after reopening

1. Define canonical emission recipes for every admitted definition family,
   then add a `cranelift-object` emitter for baseline x86_64 Linux ELF/PIC and
   the accepted ISA profile. A first slice may intentionally admit only an
   ordinary leaf. Produce one deterministic object and complete manifest per
   exact module artifact; reject unresolved or private imports.
2. Make generated `dreamvm build` projects compile or copy those exact objects,
   link them statically, retain their descriptors under dead stripping, and
   expose enough provenance for diagnosis. Artifacts are build inputs, not
   runtime-loaded sidecars.
3. Register the retained catalog without letting a stale artifact publish.
   Bind only an exact committed current module generation through the existing
   dispatch slots; reload, delete, purge, and old-code execution preserve their
   current generation rules and fall back safely.
4. Differentially prove interpreter/JIT/AOT equivalence across supported
   instructions, errors, reductions, tracing/deopt, closures, reload, old code,
   and concurrent publication. Unsupported code remains bytecode-executable.
5. Measure build time, object/executable size, boot-to-ready, page faults, RSS,
   instruction counts, and representative workloads before widening targets or
   combining artifacts with BootImage/application assembly.

## Completion gates

- Object bytes and manifests depend only on the exact persistent key, accepted
  target, source, IR, and declared imports—not paths, traversal order,
  timestamps, pointers, JIT namespaces, or process state.
- The static-link path proves archive retention, duplicate handling, dead
  stripping, and exact descriptor discovery in a generated executable.
- Runtime publication is current-generation-only and stale or incompatible
  artifacts take a typed non-native fallback without corrupting code state.
- Differential tests preserve BEAM behavior and scheduler accounting; AOT never
  becomes the only representation required to run a module.
- Public AOT documentation appears only when a supported build-and-run workflow
  exists. Until then, maintainer docs describe it explicitly as internal.
