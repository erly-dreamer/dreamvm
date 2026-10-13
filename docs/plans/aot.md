# Build-time AOT

## Outcome

DREAM can compile exact BEAM module generations into deterministic
baseline native objects during assembly, retain them in a generated executable,
and bind them only to the matching committed current generation while keeping
bytecode and relocatable IR for compatibility, tracing, and deoptimization.
AOT changes startup and execution cost; it does not change BEAM semantics or
make arbitrary OTP versions interchangeable.

AOT also provides the deterministic inspection surface for DREAM's shared
native compiler. Maintainers must be able to select one exact native
definition, relate its generated code to the originating BEAM instructions and
lowering decisions, and use that evidence to improve shared lowering. C BEAM
remains the semantic oracle and external performance reference; matching its machine
code is not an AOT goal.

ADR 0038 owns the native ABI, artifact identity, target, and static-link
decision. The [native-code scope](../crates/dreamvm-native-code.md) and
[Cranelift JIT scope](../crates/dreamvm-jit-cranelift.md) own the current
contracts. Runtime certification, measurements, and the product decision are
complete for the admitted baseline target. AOT remains internal because the
evidence establishes a valuable maintainer diagnostic and assembly primitive,
but not a supported user workflow with a material product advantage.

## Workflow

Checked items are prerequisites already on main. The AOT arc is complete at
the private product boundary. Canonical recipes, complete
module emission, strict import validation, deterministic objects and manifests,
static archive retention, exact descriptor discovery, and ordinary retained
execution in a generated release are landed. Recursive SCC and fused-wrapper
catalog entries bind their complete generation-local context group and execute
natively in the generated release proof. Scheduler-local reload, delete, and
purge retirement is certified for both recursive and fused publication.
Required process call tracing has generated-release proof that it keeps
ordinary and recursive retained text inactive and runs through typed bytecode
fallback. Separate generated releases prove specialization-miss replay for an
ordinary retained entry and for a recursive group after native mutual-call
descent. The retained recursive and fused deopt backstop retires complete
publication groups until epoch reset. The admitted runtime-semantic matrix is
complete. One ordinary generated workload proves
retained AOT, cold typed bytecode, and hot dynamic JIT produce the pinned OTP
result while tier-specific counters prove which path executed. A generated
release also proves a retained self-tail loop crosses a scheduler slot with the
same exact reduction charge in retained AOT and the dynamic JIT. Seven
zero-iteration calls to the same definition stay in the interpreter and match
their retained AOT reference before the eighth call activates the JIT.
Typed-hot retained
fused recursion now parks its
native continuation and resumes through the exact retained wrapper instead of
reconstructing interpreter frames at every scheduler slot. Focused `mf/1` and
`mg/1` coverage proves exact results and reductions across multiple slots,
native re-entry, and stale-epoch rejection. A generated release also resolves a
retained module-value coordinate through the exact activated generation,
decodes a retained bit-syntax command material and select-case vector, and
resolves a retained operand vector with dense literal references before
executing the matching ordinary entries natively against pinned C BEAM. A
retained map-association entry also accepts and returns
heap-owned maps across the native boundary while preserving pinned C BEAM
behavior. Dynamic float-register entries remain rejected from static
retention, with a generated release preserving their typed bytecode behavior
against pinned C BEAM. A generated release also keeps an unsupported exception
and stacktrace module out of the static catalog while typed bytecode preserves
its verbatim re-raise behavior. Matched static and live diagnostic capture then
attributes one binary-parse residual to match-context and term ownership rather
than forcing a compiler specialization. The completed product decision keeps
AOT unavailable to users while preserving it as an internal assembly and
performance-analysis capability.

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

> **Current boundary.** The private consumer projection, complete
> definition graph, pre-emission CLIF import validation, final ELF inspection,
> exact manifest product, generated-project materialization, static linking,
> descriptor retention, and executable-side provenance are complete.
> Canonical literal
> ETF blobs now live in readonly object data and the same final-ELF inspection
> supplies their manifest identities. Canonical select-case vectors use the
> same path, and operand vectors encode literal references as dense ordinals
> rather than pointers. Every current bit-syntax command variant has an
> exhaustive stable tagged encoding. Strict decoding reconstructs every
> current material family after verifying its manifest identity and canonical
> envelope. Generated executables now submit the retained catalog to
> scheduler-local Cranelift hooks. Ordinary independent entries bind, publish,
> and run only for the exact committed current raw-BEAM generation. Recursive
> SCC and fused-wrapper entries bind their complete context closure as one
> generation-owned group before any member is published. A separate generated
> release proves retained fused-wrapper and fused-body execution against pinned
> C BEAM. Unsupported roles and nonrecursive multi-definition roots remain
> typed bytecode fallback, with the latter policy certified against a real
> local-call artifact. Reload, delete, and purge retirement are certified for
> recursive and fused publication. Generated releases prove process call
> tracing keeps otherwise retained ordinary and recursive entries on typed
> bytecode fallback. Generated releases prove specialization-miss replay for
> both an ordinary retained entry and a recursive group after native mutual-call
> descent. Persistent recursive or fused deoptimization retires the complete
> retained publication group until epoch reset. Focused and generated-release
> old-generation coverage rejects retained text and executes the exact bytecode.
> A generated release also enters a recursive retained group before a deep
> arithmetic guard miss, then preserves the pinned `error:badarith` class and
> reason through typed replay. A generated release retains a captured-fun
> catalog definition while callable dispatch stays typed, and a rejected
> badarity entry preserves pinned handling through typed bytecode. A mixed
> retained and rejected generated module also preserves the
> pinned immediate receive-timeout result through typed bytecode.
> A module with no admitted definitions emits no artifact, and its empty-catalog
> generated release preserves pinned reference-tagged self-send and matched
> selective-receive behavior through typed bytecode. A generated release
> decodes the linked `bin_match:sum_words/1` bit-syntax command material,
> completes the retained entry natively, and preserves the pinned C BEAM
> result. Another generated release decodes the exact linked select-case vector
> for `select_arity_test:arity/1`, takes the three-element tuple branch natively,
> and preserves the pinned C BEAM result. The retained
> `bignum_literal:pair/0` entry likewise resolves its linked module-value
> coordinate through the exact activated generation into a generation-owned
> term, completes natively, and preserves the pinned compound bignum result. The
> retained `jit_shared_callout_literals:wrap/1` entry resolves
> its linked operand vector to three generation-owned atom literals and the live
> argument register, completes natively, and preserves the pinned tuple result.
> A retained `map_ops_test:assoc_guarded/3` entry updates a heap-owned map
> through the indirect runtime-helper table, returns the complete map to its
> bytecode wrapper, and preserves the pinned C BEAM field values.
> The retained `callext_bif_loop:run/2` self-tail loop also crosses a scheduler
> slot in the generated release, preserves the pinned result, and charges the
> exact same reductions as the eighth, dynamically compiled call of a
> raw-source-mismatched generation. Seven preceding zero-iteration calls stay
> cold and match a retained AOT zero-iteration reference.
> Typed-hot retained `rec_mutual:mf/1` and `mg/1` fused entries preserve their
> exact continuation member across scheduler slots, re-enter the retained
> wrapper natively, and match typed bytecode results and reductions. Static
> binding derives continuation sites from the exact raw module and live BIF
> inventory through the same canonical admission used for dynamic compilation;
> fused groups outside that admission publish no native resume.
> A generated release records `float_arith:fadd_args/2` as rejected, observes
> no retained execution, and preserves real `fconv` plus `fadd` behavior
> through typed bytecode against pinned C BEAM.
> A generated release emits no artifact for `raise_reraise_test`, observes no
> retained execution, and preserves the exact captured stacktrace across
> `erlang:raise/3` and typed bytecode against pinned C BEAM.
> Future admitted roles and semantic modes inherit the same certification
> obligation; they are not incomplete work in the current admitted matrix.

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
- [x] Emit one deterministic object and complete manifest per exact module
  artifact; reject unresolved, private, or incompatible imports. The
  current product records exact object identity, ABI requirements, definitions,
  linkage, calling conventions, catalog order, rejected entries, local-context
  bindings, code sizes, and reviewed relocations from one final-ELF
  inspection. Dense context bindings and machine relocations remain distinct:
  every actual relocation requires a declared binding, while an unused
  conservative binding does not fabricate a call site. Lowering inventories
  are retained rather than discarded. Canonical typed envelopes, readonly
  local data symbols, and exact object-to-manifest validation are complete for
  portable ETF literals, dense select-case vectors, pointer-free operand
  encodings, and every current typed bit-syntax command. Nonportable terms
  fail closed at their exact material ordinal.
- [x] Make generated `dreamvm build` projects compile or copy exact objects,
  link them statically, retain descriptors under dead stripping, and expose
  artifact provenance without runtime-loaded sidecars. The production
  `dreamvm-jit-cranelift` emission seam now returns one exact module's object
  and manifest from a caller-supplied persistent key, with private planner and
  backend details hidden behind an opaque fail-closed error. On the baseline
  target, the generated-project pipeline consumes each canonical application
  archive, lowers every exact BEAM module in an order-independent atom domain,
  calls that seam, and stages digest-named objects and canonical manifests
  transactionally. Its canonical provenance consumes
  `StaticArtifactRegistrationPlan::from_manifest` for linker symbols and dense
  ordinals rather than rediscovering catalog entries in CLI glue. A canonical
  generated link plan passes each exact object directly to the baseline linker
  and roots both the native-code-owned catalog symbol and every planned entry.
  Generated Rust constructs the inert catalog descriptors from that same
  projection, embeds each exact canonical manifest, and references every
  linked material symbol by definition identity, dense ordinal, pointer, and
  length. Executable startup validates the artifact digest, exact catalog
  entry inventory and order, dense entry ordinals, and every material identity.
  A release-link test inspects the final ELF after section garbage collection
  and proves manifest and material bytes survive.
- [x] Register the retained catalog without publishing stale artifacts and bind
  only the exact committed current module generation through existing dispatch
  slots. Generated startup now discovers the descriptor slice, and each
  scheduler-local hook reconciles its dense BIF fingerprint before admission.
  Exact raw-BEAM identity must also match the module table's current generation;
  staged `on_load` candidates and old generations cannot enter this path. The
  ordinary independent entry subset owns decoded materials and a
  generation-specific context, and ext-call-safe entries publish through the
  existing epoch-reset MFA slot. Recursive SCC and fused-wrapper entries bind
  the complete local-context closure before publishing any member. A generated
  release executable proves a retained ordinary entry from the committed
  `trace_events` fixture completes natively with the pinned C BEAM result.
  Focused generation-identity coverage proves staged and replacement
  generations cannot bind retained text. A separate generated release proves
  that the retained `rec_mutual` fused wrapper enters native code, retains its
  complete fused-body context, completes without deoptimization, and returns
  the pinned C BEAM result. Another generated release requires the retained
  `bin_match:sum_words/1` definition to carry a linked bit-syntax command
  material, decodes that material into the generation-owned context, completes
  native execution, and returns the pinned C BEAM result. The retained
  `select_arity_test:arity/1` definition likewise carries its exact linked
  select-case vector, takes the three-element tuple branch natively, and returns
  the pinned C BEAM result. The retained `bignum_literal:pair/0` definition
  carries its exact linked module-value coordinate, resolves it through the
  exact activated generation into a generation-owned term, completes natively,
  and returns the pinned compound bignum result. The retained
  `jit_shared_callout_literals:wrap/1` definition
  carries its exact linked operand vector, resolves dense literal ordinals and
  the live argument register, completes natively, and returns the pinned tuple
  result. A retained `callext_bif_loop:run/2` self-tail loop repeatedly reaches
  the pinned `erlang:++/2` implementation through the generated executable's
  indirect runtime-helper table, completes natively, and preserves the pinned
  C BEAM list result. At scheduler-scale depth, that retained loop crosses a
  slot and charges the exact same reductions as the eighth dynamic-JIT call.
  Seven preceding zero-iteration calls to the same definition stay in the
  exact-source interpreter and match a retained AOT zero-iteration reference.
  Tier counters prove that the mismatched generation cannot enter retained
  text, that the cold calls do not compile, and that the scheduler-scale call
  completes dynamically. The split is necessary because each interpreted
  self-tail backedge is another hotness observation. A retained
  `map_ops_test:assoc_guarded/3`
  entry invokes `put_map_assoc` through that table, preserves an existing
  field, inserts the requested field, and returns the heap-owned map to bytecode
  with the pinned C BEAM result. A real `trace_events:call_add/2` artifact
  certifies nonrecursive multi-definition roots remain typed fallback.
  Typed-hot retained fused entries use their linked wrapper and context as the
  resume handle. Binding recomputes the exact continuation-site table from the
  current raw module and BIF inventory, and publishes it only when canonical
  fused and typed-hot admission both agree. Focused `mf/1` and `mg/1` runs cross
  multiple scheduler slots with exact typed-bytecode results and reductions,
  while a non-typed-hot fused group publishes no resume metadata.
- [x] Preserve reload, delete, purge, old-code execution, tracing/deopt, and
  typed non-native fallback. Epoch reset and typed fallback cover ordinary,
  recursive, and fused retained entries. Focused runtime coverage proves
  reload, delete, and purge retire complete recursive graphs, reject old
  generations, and rebuild current bindings under the new epoch. Generated
  releases activate process call tracing in real BEAM code before reaching
  otherwise retained ordinary and recursive entries, observe no static
  execution attempt or completion, and preserve the pinned C BEAM results
  through bytecode. A generated release also enters an ordinary retained entry
  with non-fixnum operands, observes no native completion after the guard miss,
  and preserves the pinned C BEAM result through bytecode replay. A recursive
  retained group receives only fixnum entry operands and descends through native
  mutual calls before a base multiplication overflows the i64 specialization;
  the generated release observes no native completion and preserves the pinned
  C BEAM result through whole-group bytecode replay. Focused retained-runtime
  coverage proves the deopt backstop retires complete recursive and fused
  publication groups, records typed bytecode fallback for every member, and
  permits fresh binding only after epoch reset. Focused old-generation coverage
  rejects retained text and executes the exact old bytecode. A generated release
  links the committed first `delete_reload_target` generation, replaces it with
  the committed second generation after spawning an old process, observes no
  retained-text attempt or completion, and preserves both pinned C BEAM results.
  A generated release enters the retained `rec_mutual:rev/2` fused group,
  descends through native mutual calls, and reaches a non-numeric arithmetic
  guard miss. It observes no native completion and preserves the pinned C BEAM
  `error:badarith` class and reason through whole-group bytecode replay. A
  generated release links a retained catalog definition for
  `fun_call_test:make_fun_env/1`, while callable dispatch records no native
  attempt or completion and preserves successful captured-environment fun
  construction and invocation through typed bytecode against pinned C BEAM.
  The same release records `apply_badarity/0` as rejected, observes no retained
  execution, and preserves `badarity_caught`.
  A generated release retains native arithmetic in `trace_events` while
  recording the exact `recv_one/0` entry as rejected, observes no retained
  execution for that entry, and preserves the pinned `no_message` immediate
  receive-timeout result through typed bytecode.
  A generated release for `recv_marker_test`, whose definitions are all
  unsupported by static AOT, proves assembly emits no object or manifest,
  exposes an empty linked catalog, observes no retained execution, and
  preserves the pinned reference-tagged self-send and matched selective-receive
  result through typed bytecode. A generated release records the exact
  `float_arith:fadd_args/2` float-register entry as rejected, observes no
  retained execution, and preserves its pinned `fconv` plus `fadd` result
  through typed bytecode. A generated release for `raise_reraise_test`, whose
  exception and stacktrace definitions are all unsupported by static AOT,
  proves assembly emits no object or manifest, exposes an empty linked catalog,
  observes no retained execution, and preserves its captured stack verbatim
  across `erlang:raise/3` through typed bytecode against pinned C BEAM. The
  current admitted semantic-mode coverage is complete.

### A4 — certification and product decision

The equivalence gate is a matrix rather than one undifferentiated claim.
Generated-release tests prove observable behavior against pinned C BEAM and
assert which native tier did or did not execute. Focused tests cover internal
ownership and publication invariants that C BEAM does not expose.

| Semantic area | Generated-release differential | Focused certification | Remaining gap |
| --- | --- | --- | --- |
| Supported instructions | Retained arithmetic, BIF tail calls, bit syntax, select cases, literals, operand vectors, and map association match pinned C BEAM. The ordinary arithmetic case also runs the same exact-source semantics cold in the interpreter and hot in the dynamic JIT, with mode counters proving all three paths. | Dynamic JIT and interpreter equivalence tests cover the currently admitted instruction families and require real native compilation. | The three-mode generated proof is one ordinary fixnum family, not an exhaustive cross-product of every supported instruction and material family. |
| Errors | A retained recursive error enters native code, misses its specialization, and replays through typed bytecode to preserve pinned `error:badarith`. Rejected fun and stacktrace entries remain typed fallback. | JIT exception and deopt tests cover native guard, unwind, and replay contracts. | This is representative rather than an exhaustive error cross-product. Each newly admitted error-producing shape inherits the same proof obligation. |
| Reductions | Seven zero-iteration exact-source calls stay in the interpreter and match a retained AOT reference. The eighth call activates the dynamic JIT, crosses a scheduler slot, and matches the retained scheduler-scale result and reductions. Tier counters prove each execution mode. Interpreted self-tail backedges count as hotness observations, so using scheduler-scale work for cold warmup would compile during the first invocation. | Dynamic JIT versus interpreter tests cover straight-line, branch, inline, and recursive accounting; retained fused recursion has exact result and reduction coverage across resumes. | None for the exact self-tail accounting contract. General recursive SCC bursts remain explicitly approximate outside typed-hot retained resume. |
| GC and X-root ownership | Retained `alloc_pressure_probe:build/2` carries a growing list in X1 through self-tail execution. The generated release requires positive scheduler GC accounting plus increased static attempts and completions, then matches the pinned stable list length `20000`. | Allocation-pressure tests pin the young soft-cap trigger, slot-boundary collection, and full live-list survival through the scheduler and collector. | This proves retained self-tail X roots across forced slot GC. Process-local `minor_gcs` values are launch-context diagnostics, not the differential oracle. Heap-in-Y roots in fused continuation state and general Y-register coverage remain open. |
| Closures and local-context ownership | Captured-fun construction can have a retained catalog entry while callable dispatch stays typed with zero native attempts; rejected badarity construction also stays typed. Retained recursive and fused wrappers execute with their linked local contexts, and operand material returns generation-owned terms. | Complete recursive groups, shared fused bodies, shared call-out material ownership, and generation lifetime are pinned directly. | Closure creation and callable closure dispatch are not admitted, so this is an explicit typed-fallback boundary and not a native closure claim. Future admission requires its own generated proof. |
| Tracing and deopt | Process call tracing, initial `save_calls`, call-count profiling, and an attached line debugger with an installed breakpoint keep retained entries on typed bytecode with zero native attempts and completions while matching pinned C BEAM. Ordinary and recursive specialization misses replay to the pinned result, including recursive error replay. | One runtime authority rejects process trace flags, `save_calls`, alias tracing, all call-profile modes, `erts_debug` interpreted breakpoints, debugger attachment, and debugger line breakpoints across local, external, process-aware, and parked-resume paths. Mid-flight takeover materializes the typed continuation without a native-resume count. Whole-group demotion and fresh-epoch recovery are pinned for recursive and fused publication. | The generated cases are representative, not an exhaustive cross-product. Future admitted authority or deopt shapes must add the corresponding generated differential. |
| Reload and old code | A generated release runs old and replacement generations with pinned C BEAM results and proves the old exact source identity cannot enter retained text. | Reload, delete, purge, VM handoff, exact-generation rejection, and fresh binding after epoch reset cover ordinary, recursive, and fused entries. | The current exact-generation gate is closed. A future native role or generation-binding mechanism inherits this proof obligation without requiring an artificial role cross-product today. |
| Concurrent publication | Not applicable as a generated C BEAM differential. Publication is an internal DREAM mechanism with no direct BEAM observable. | Multi-scheduler ordinary, recursive, and fused tests require scheduler-local complete graphs. Epoch-race tests discard unpublished stale graphs and retry the exact generation after reset. | None for the current internal publication boundary. A generated publication race would test implementation timing, not additional BEAM semantics. |

- [x] Differentially prove interpreter/JIT/AOT equivalence across supported
  instructions, errors, reductions, closures, tracing/deopt, reload, old code,
  and concurrent publication. The matrix above records the current split
  representative coverage without treating focused ownership proofs as full
  generated differentials or claiming an exhaustive cross-product.
- [x] Prove reproducible object, manifest, archive-retention, duplicate-symbol,
  dead-stripping, and exact descriptor-discovery behavior in a generated
  executable. Cross-process tests vary paths, timestamps, traversal order,
  retained allocation addresses, JIT namespaces and controls, prior emitter
  use, and process state. Release tests exercise real static archives, linker
  roots, section garbage collection, exact catalog discovery, deduplication by
  artifact identity, and named collision rejection.
- [x] Measure build time, object and executable size, boot-to-ready, faults,
  RSS, instruction counts, and representative workloads before widening
  targets or combining AOT with BootImage/application packaging. The focused
  generated `rec_mutual:mf/1 40` comparison exposed retained full-unwind work:
  `39,243,881,539` boot-subtracted instructions versus `15,716,764,204` for the
  matched fallback control (`2.496944x`). After retained typed resume, the same
  clean generated-release matrix records `14,588,142,006` versus
  `15,699,642,508` (`0.929202x`), with workload relative standard deviations
  of `0.00%` and `0.06%`. Its certified typed-bytecode float control records
  `19,349,535,777` versus `19,348,384,359` (`1.000060x`), with `0.00%`
  variability for both rows. The quiet-host rerun records
  `14,588,081,664` retained instructions versus `15,726,787,810` fallback
  (`0.927594x`), while its typed control remains neutral at `1.000070x`.
  It also records a 75.859-second cold generated build, a 0.554-second locked
  warm build, and ten alternating readiness samples. AOT and fallback median
  readiness were 43.367 ms and 43.493 ms. Median RSS was 268,772 KiB and
  265,140 KiB, with the difference inside the AOT row's median absolute
  deviation. The measurement inventory is complete, but it provides no stable
  startup or RSS advantage. Current admitted-boundary certification is now
  complete; the product decision is a deliberate support judgment rather than
  a missing build, measurement, or semantic row. See the
  [quiet-host matrix](../perf/runs/aot-generated-matrix-2026-07-31.md).
- [x] Decide whether the evidence justifies a supported public AOT workflow.
  Keep AOT private: retained recursion improves instructions, but the matrix
  shows no stable readiness or RSS advantage, the matched binary-parse case is
  neutral between AOT and JIT, and the current target and lifecycle contract is
  intentionally narrow. Reopen public support only for concrete user demand,
  broader measured benefit, and an explicit platform and lifecycle contract.

### A5 - native-code observability and shared optimization loop

The deterministic AOT product is the stable microscope for DREAM's own native
pipeline. This track does not require AOT and JIT machine bytes to match. It
requires exact source and definition identity, shared lowering provenance, and
enough source attribution to explain the code DREAM generated. Improvements
before the object/JIT backend split should normally reach both tiers; final
relocation, linking, memory placement, and code-model differences remain
backend-owned.

The runtime observability authority is also the deoptimization boundary for
this loop. Native entry and typed-recursion resume are permitted only while
process tracing, `save_calls`, alias tracing, call profiles, interpreted
breakpoints, debugger attachment, and debugger line breakpoints are all
inactive. Authority activation while a continuation is parked transfers it to
typed bytecode at the exact pending call boundary without incrementing native
resume diagnostics. This keeps diagnostic counters honest and gives future
code analysis a precise answer to whether machine code actually ran.

- [x] Promote the
  [AOT/JIT code-generation comparison](../perf/experiments/aot-jit-codegen-comparison.md)
  from a blocked design note to the current diagnostic contract. Keep the
  workflow maintainer-only and opt-in.
- [x] Add a versioned per-definition diagnostic sidecar without expanding the
  runtime manifest or native ABI. Record exact raw-BEAM and artifact identity,
  MFA navigation data, entry label, native role, emission recipe, admission or
  rejection reason, available and consumed type facts, emitted and elided
  guards, helper calls, materializations, reduction/yield/deopt paths, CLIF,
  backend VCode, machine bytes, source ranges, code size, frame information,
  and relocations when the selected backend exposes them.
- [x] Attribute lowered instructions to original BEAM instruction offsets.
  Reuse the source-IP vectors already carried by ordinary, recursive, fused,
  and tail lowering, attach Cranelift source locations before instructions are
  built, and capture the compiled-code metadata after definition but before
  the shared context is cleared. Compiler-generated prologue, wrapper, guard,
  reduction, yield, error, and deopt code needs explicit synthetic attribution.
- [x] Add a deterministic one-definition inspector selected by exact artifact
  identity plus entry-label/role, with MFA as a human navigation aid. It should
  emit the smallest useful BEAM, CLIF, VCode, disassembly, relocation, and
  decision view and retain hashes plus exact tool/compiler provenance. The
  maintainer-only `cargo xtask inspect-native-code` command reads one strict
  record, requires the artifact or live-comparison digest when present, and
  uses fixed raw-binary x86_64 options with an exact caller-selected `objdump`
  version. Live addresses remain visibly non-comparable. Schema 1 rejection
  records do not carry a native role, so they fail the exact-definition
  selector instead of fabricating one.
- [x] Strengthen the sharing proof. For the same raw BEAM, definition identity,
  emission recipe, shared policy, and compiler identity, compare canonical
  completed CLIF and the semantic decision record produced through AOT and JIT
  front halves. Do not compare final object bytes with live JIT bytes. Move
  toward one backend-neutral lowered-definition set consumed by both adapters
  when that removes duplicated admission or orchestration decisions.
- [x] Prove the workflow on one current code-generation residual: profile a
  named workload, select an executed native definition, attribute a concrete
  cost to BEAM and lowering decisions, then either test one shared change or
  route a negative finding after proving semantic and tier activation. Retain
  counter plus interleaved wall evidence for both AOT and JIT. A runtime,
  scheduler, allocation, or native-coverage gap is a valid negative result and
  must be routed to its owning subsystem rather than forced into generated-code
  work. The first
  [binary-parse experiment](../perf/runs/aot-jit-binparse-attribution-2026-08-01.md)
  records that negative result: the exact generated body is too small a
  share of samples to be worth new compiler code, while helper and
  term-ownership costs dominate.
- [x] Keep diagnostic stability honest. Exact CLIF, VCode, and bytes are
  reproducibility evidence only under the same Cranelift version and complete
  flag set, both already represented by artifact identity. Across compiler
  upgrades, compare versioned semantic decisions and rebaseline structural and
  dynamic metrics; do not add golden assembly to ordinary CI.
- [x] Classify specialization evidence before it changes lowering. Verified
  bytecode facts may remove checks. Exact-generation facts may specialize only
  that generation. Observed runtime types are hints that require guards and
  correct replay. Any profile or external fact set that can change persistent
  AOT output must have exact provenance in artifact identity; unverified
  language metadata cannot justify an unguarded semantic assumption.

## Current implementation boundary

The codebase has an exact raw-source identity, deterministic persistent key and
artifact-local symbols, a versioned two-pointer native entry/context ABI,
backend-neutral Cranelift declaration/definition/lowering, stable typed
materialization stores, an indirect validated runtime-helper catalog, and one
private complete object-plus-manifest product for portable literals and
select-case, operand, and bit-syntax vectors. JIT finalization and
executable-memory ownership remain in the JIT adapter. Canonical static
material decoding, generated static linking, descriptor retention, and
executable-side provenance are complete. Generated descriptors also retain and
validate embedded canonical manifests and exact material slices. Generated
startup submits those descriptors to scheduler-local hooks. The exact
committed current raw-BEAM generation can bind and run an ordinary independent
entry with decoded materials through the existing dispatch ownership.
Recursive SCC and fused-wrapper entries now bind the complete local-context
closure in one generation-owned group before publication. A generated release
executes a retained fused wrapper and body with exact linked material identity
and the pinned C BEAM result. Typed-hot fused groups additionally derive their
exact continuation sites while binding that graph. Their entry wrappers keep a
preseeded resume member instead of replacing it with the wrapper's fixed
initial member, so parked retained recursion resumes in native code without
widening the static descriptor ABI or exporting the private fused body.
Process call tracing keeps otherwise retained
ordinary and recursive entries on typed bytecode fallback in generated
releases. Generated releases prove specialization-miss replay for an ordinary
retained entry and for a recursive group after native mutual-call descent.
Persistent recursive or fused deoptimization retires the complete retained
publication group until epoch reset. Focused and generated-release
old-generation coverage rejects retained text and runs through exact bytecode.
Generated-release recursive error replay enters retained text, exits on a deep
arithmetic guard miss, and preserves the pinned C BEAM exception class and
reason through bytecode. A generated release links retained
`fun_call_test:make_fun_env/1`, but callable dispatch makes no native attempt
or completion and preserves successful captured-fun construction and
invocation through typed bytecode. It keeps rejected `apply_badarity/0`
entirely on typed bytecode and preserves the pinned badarity result.
The mixed `trace_events` generated module retains supported arithmetic while
keeping `recv_one/0` on typed bytecode and preserving the pinned immediate
receive-timeout result.
The unsupported `recv_marker_test` module produces an empty generated catalog
and preserves pinned reference-tagged self-send and matched selective receive
through typed bytecode.
The retained `bin_match:sum_words/1` entry consumes its linked bit-syntax
command material and preserves the pinned C BEAM integer result through native
execution.
The retained `select_arity_test:arity/1` entry consumes its linked select-case
vector, selects the three-element tuple branch, and preserves the pinned C BEAM
atom result through native execution.
The retained `bignum_literal:pair/0` entry consumes its linked module-value
coordinate, resolves it through the exact activated generation, and preserves
both pinned C BEAM bignums through native execution.
The retained `jit_shared_callout_literals:wrap/1` entry consumes its linked
operand vector, resolves its literal and register elements, and preserves the
pinned C BEAM tuple through native execution.
Unsupported roles and nonrecursive multi-definition roots stay on typed bytecode
fallback, with a real local-call artifact certifying the latter policy.

For baseline-target generated projects, assembly now derives backend policy
through the Cranelift-owned key constructor and runtime provenance from the
pinned OTP release, selected runtime archives and features, helper catalog, and
exact lowering-time BIF table. It emits every application BEAM into an isolated
staging directory, validates each returned object against its manifest, writes
digest-named object and canonical manifest files, and replaces the generated
AOT directory only after the complete set succeeds. A malformed or
nonportable module leaves the last complete set untouched. The provenance
inventory records application and module identity plus only the catalog
entry and material identities, symbols, and ordinals supplied by the
native-code registration projection.
The generated build script consumes a canonical explicit link plan, passes
each digest-named object directly to the linker, and roots the canonical
catalog and entry symbols under section garbage collection. Generated Rust
constructs inert `StaticArtifactRegistration` values, embeds the canonical
manifest and provenance records, and references every exact linked material
slice. Startup validation rejects malformed manifests, stale or reordered
catalog entries, and material identity mismatches before installing the
immutable descriptor inventory. Scheduler-local reconciliation rejects a
changed BIF inventory as typed bytecode fallback. Binding constructs a
generation-specific `CodeCtx` for an ordinary independent entry or a complete
recursive context group only when its raw BEAM digest is the committed current
module-table generation. The existing dispatch epoch retires complete ordinary,
recursive, and fused publications on reload, delete, and purge. Admission that
races an epoch move discards its unpublished graph and retries. An old or
deleted generation remains typed non-native and cannot republish retained text.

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
infer them from a role.

The private object-consumer projection now retains only those stable values plus
catalog-versus-internal linkage and dense local-context ordinals. A
module-emitter-owned arena declares the complete graph before resolving those
bindings; its Cranelift function IDs never enter the plan or native ABI.
Completed CLIF must identify the bound definition exactly. Every direct import
must resolve through namespace zero to an allowed local binding with the exact
native signature and relocation metadata. Runtime helpers remain indirect
table calls, while libcalls and every other external symbol class fail closed.

The complete module adapter consumes that projection without rerunning graph
admission. It accepts only the exact baseline target/compiler/codegen policy,
defines the closed graph through one `ObjectModule`, and retains each
definition's lowering inventory. Portable literals, dense select-case vectors,
and pointer-free operand encodings use the versioned canonical material
envelope and exact readonly data symbols. Every current bit-syntax command
variant uses an exhaustive stable tagged encoding in the same envelope.

The adapter parses the finished ELF rather than trusting completed CLIF alone.
Exact symbols and linkage must match the plan, every nonempty undefined symbol
fails, and only reviewed local branch relocations are accepted. The same
inspection inventory supplies definition code sizes and relocations to the
manifest. The manifest binds the exact persistent key, object digest, ABI
requirements, definitions, catalog order, local contexts, rejected entries,
and relocations back to the object bytes. Context bindings describe the dense
runtime table; relocations independently describe actual final-object call
sites and must all resolve through that table. Generated-project file
materialization, static linking and retention, executable provenance, and typed
material decoding are complete. Generated Rust directly references retained
material symbols and embeds the matching canonical manifest, so runtime needs
no filesystem sidecar to validate them. Runtime publication, construction of a
generation-owned material store and `CodeCtx`, dispatch binding, and execution
are complete for ordinary, recursive SCC, and fused-wrapper catalog entries.
Reload, delete, and purge retirement are certified for those entries.
Generated-release certification covers ordinary and recursive native execution
and traced ordinary and recursive bytecode fallback. Ordinary and recursive
specialization-miss replay are also certified, with the recursive case
descending through native mutual calls. Nonrecursive multi-definition roots are
certified typed fallback. Generated-release recursive error replay preserves
`error:badarith` after a deep native guard miss. Focused deopt-backstop coverage
retires complete recursive and fused publication groups until epoch reset.
The ordinary retained arithmetic release also runs an exact-source variant
through three cold wrapper calls, each of which reaches the arithmetic callee
twice, then runs a fourth call that takes the callee through the dynamic
hotness threshold. It requires no dynamic cache insertion or completion during
the interpreter calls, then requires both dynamic compilation and native
completion on the hot call, while retained-entry counters remain unchanged.
All three results match the pinned C BEAM output.
Focused and generated-release old-generation coverage rejects retained text
before exact bytecode execution. Generated-release fun coverage proves
`make_fun_env/1` has a retained catalog definition while callable dispatch
makes no native attempt or completion, then preserves pinned successful
captured-environment fun construction and invocation through typed bytecode.
Rejected `apply_badarity/0` performs no native execution and preserves
badarity handling through typed bytecode.
Generated-release receive coverage keeps the exact `recv_one/0` entry rejected
beside retained native arithmetic and preserves the pinned immediate timeout
result through typed bytecode.
Generated-release selective-receive coverage proves an unsupported module emits
no object or manifest, exposes an empty linked catalog, performs no retained
execution, and preserves pinned reference-tagged self-send and message matching
through typed bytecode.
Generated-release bit-syntax coverage proves the retained manifest names the
required command material, executable startup decodes the linked bytes into the
exact code context, and the ordinary entry completes natively with the pinned
C BEAM result.
Generated-release select-case coverage proves the retained manifest names the
exact control-flow vector, executable startup decodes its linked bytes into the
matching code context, and the ordinary entry takes the expected branch
natively with the pinned C BEAM result.
Generated-release literal coverage proves the retained manifest names the exact
module-value coordinate, executable startup resolves it through the exact
activated generation into a generation-owned term, and the ordinary entry
returns the compound bignum tuple natively with the pinned C BEAM result.
Generated-release operand coverage proves the retained manifest names the exact
operand vector, executable startup resolves its dense literal references into
generation-owned terms, and the ordinary entry combines them with a live
register operand natively with the pinned C BEAM result.
Generated-release runtime-helper coverage proves a retained self-tail loop
repeatedly calls `erlang:++/2` through the executable's indirect helper table,
completes natively, crosses a scheduler slot, and preserves the pinned C BEAM
list result. The same generated executable runs a raw-source-mismatched
generation seven times through cold typed bytecode with zero iterations and
once through the dynamic JIT at scheduler-scale depth. Each cold call matches
the retained zero-iteration result and reduction total. The hot call matches
the retained scheduler-scale result and reduction total. Counters prove those
tier choices and exclude retained text. Self-tail backedges contribute hotness,
so the cold calls deliberately stop before the backedge.
Generated-release allocation-pressure coverage proves retained
`alloc_pressure_probe:build/2` binds its self-tail loop as one ordinary retained
entry, returns to the scheduler while its growing list remains in X1, and
completes collections at slot boundaries. Positive GC accounting and
retained-entry attempt and completion counters accompany the pinned
stable list length `20000`, so bytecode fallback cannot masquerade as the
retained proof and collection cannot truncate the live list. Process-local
`minor_gcs` values remain cadence diagnostics rather than a differential
oracle. This deliberately makes no heap-in-Y fused continuation claim.
Generated-release map coverage proves a retained guarded entry accepts a
heap-owned map, performs `put_map_assoc` through the indirect helper table, and
returns the complete update to bytecode with the pinned C BEAM field values.
Generated-release float coverage proves the sustained dynamic float-register
loop remains rejected from static retention, performs no retained execution,
and preserves its pinned C BEAM `fconv` plus `fadd` result through typed
bytecode. The A4 measurement harness uses the same certified loop as its
representative typed-fallback instruction control.
Generated-release stacktrace coverage proves an unsupported exception module
emits no static artifact, exposes an empty linked catalog, performs no retained
execution, and preserves a captured stack verbatim across `erlang:raise/3`
through typed bytecode against pinned C BEAM.
The semantic matrix is complete for every currently admitted role and
fallback boundary. A future role, material family, target, or authority shape
inherits the corresponding generated or focused proof obligation rather than
retroactively reopening this arc.

[AOT/JIT code-generation experiment note](../perf/experiments/aot-jit-codegen-comparison.md)
defines the maintainer-only diagnostic contract for deterministic artifacts as
an offline introspection surface and for focused live-JIT pairing. The first
matched capture and profile-attributed negative result are complete. This does
not make AOT available to users.

## Completion gates

- [x] Object bytes and manifests depend only on the exact persistent key, accepted
  target, source, IR, and declared imports, not paths, traversal order,
  timestamps, pointers, JIT namespaces, or process state.
- [x] The static-link path proves archive retention, duplicate handling, dead
  stripping, and exact descriptor discovery in a generated executable.
- [x] Runtime publication is current-generation-only and stale or incompatible
  artifacts take a typed non-native fallback without corrupting code state.
- [x] Differential tests preserve BEAM behavior and scheduler accounting; AOT never
  becomes the only representation required to run a module.
- [x] One exact definition can be traced from BEAM instructions and type facts
  through shared lowering to annotated native code, and a focused experiment
  proves that an optimization found through that surface reaches both AOT and
  JIT or correctly attributes the gap to another subsystem.
- [x] Public AOT documentation appears only when a supported build-and-run workflow
  exists. The completed product decision keeps the current capability private,
  so maintainer docs describe it explicitly as internal and public guides make
  no capability claim.
