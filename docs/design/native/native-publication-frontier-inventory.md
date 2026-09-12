# Native publication and binding frontier inventory

## Status and purpose

Status: Selected supporting inventory for C0 of the
[runtime architecture ceiling-removal plan](../../plans/runtime-architecture-ceiling-removal.md).

[ADR 0042](../../decisions/0042-native-execution-products-and-generation-bindings.md)
and the [native execution contract](native-execution-contract.md) own the
closed-product, complete-generation seal, late binding-open, and legacy-bridge
rules applied by this inventory.
[ADR 0044](../../decisions/0044-per-artifact-native-text-ownership.md) owns the
safe closed-object loader, by-value artifact maps, exact mapping ledger,
VM-local store, and P1 through P4 ordering applied to its text rows.

ADR 0050 fixes this inventory's current-versus-selected disposition. Current
production before 5b executes only default-on `LegacyOwningAbi12` through
`LegacyPerHookBindingV1`. Slice 5b deletes that admission and leaves every
generated route interpreter-only; its persistent tag is then rejection-only.
P3 and P4 proof work may remain unreachable, but the first new native route
opens only after C1, the completed C3 resident cutover, and the minimum C5
statepoint packet. Its exact product is initially default-off, and its first
call consumes production `RunLease`. Rows below inventory current legacy
frontiers; they do not authorize legacy publication after 5b or require every
route to become native before the bridge loses production authority.

The P4 code-server precursor is now current. Exact single and batch load
transactions retain a non-cloneable receipt through dispatch, module
generation, and epoch publication, then store one unissued generation seal in
each exact code-server slot. No native-code crate can query or take that seal.
The P4 service directory, binding open, and generated consumer remain absent.

The code server remains the sole generation-lifecycle and exact module/literal
owner. The `NativeCodeService` owns a binding directory keyed by exact
capabilities from the completed code-server transaction. Its bindings lease
that literal owner and compatible text. Activations and continuations own the
outstanding `CodeBindingLease` values minted from those bindings. The service
does not duplicate generation status or retain every lease itself.

This document records the current routes that can prepare, compile, register,
select, bind, publish, retain, retire, or invoke generated native text. It is a
closure inventory, not an implementation claim. The selected production
destination keeps exact `NativeExecutionProduct`, source, `TextArtifact`,
`CommittedGenerationSeal`, `CodeBinding`, and typed-lease identities separate.
The detailed lifetime protocol remains in
[runtime authority protocols](../runtime-authority-protocols.md). Nothing in
this inventory enables generated execution, changes the C4 or C5 sequence, or
certifies a current route as production-ready for that destination.

The inventory follows code-load commitment outward. It includes ordinary JIT,
retained static AOT, external fun and host entry, explicit code operations,
late compilation, dispatch, raw-address recovery, retirement, and shutdown. It
also records inert products and observation-only structures so a later
integration cannot accidentally promote them into publication authority.

Term representation, GC arena internals, process ingress storage, and process
lifecycle internals remain with their respective C1 through C3 owners. This
inventory names only the native publication seam where those authorities must
eventually be borrowed by C5.

## Reading the records

Each numbered record is one inventory row. Every row names:

- the exact route and current owner;
- product, source, text, and VM module-generation identity;
- the selected C4 or C5 transaction and capability it must consume;
- the condition that must fail closed;
- the prerequisite for deleting or narrowing the current bridge; and
- the multi-VM or density risk.

The frontier labels mean:

- `OPEN`: generated text can currently be bound, selected, published, or
  invoked without exact `NativeExecutionProduct` equality, a durable
  `CommittedGenerationSeal`, and the route's one-shot `BindingOpen`. Every
  `OPEN` row is a C4 blocker.
- `TRIGGER`: the route cannot publish text directly today, but can reach a
  publisher. It must acquire the exact transaction or remain incapable of
  native publication.
- `INERT`: the route creates or validates data but cannot make text callable.
- `RETIRE`: the route removes selection or retention but is not an exact lease
  protocol.
- `OBSERVE`: the route reports facts and must never become admission authority.

Identity fields use these meanings:

- product is the exact closed `NativeExecutionProduct` identity;
- source is the accepted BEAM or synthetic input identity;
- text is the owner and identity of actual executable storage; and
- VM/generation is the exact VM domain and callable module generation.

`RawBeamSha256`, an artifact key, a synthetic module generation, or a numeric
code-load epoch can be useful evidence. None is an exact VM
module-generation capability by itself.

## C4 and C5 vocabulary at this frontier

The following names come from ADRs 0042 and 0044. They are selected contract
roles. `CommittedGenerationSeal` now has a Rust implementation that is
unreachable from native publication; the later binding and lease roles remain
implementation targets.

- `NativeExecutionProduct` is a closed VM-neutral semantic product identity.
  `LegacyOwningAbi12` is its only current pre-5b executable value. Slice 5b
  leaves no executable value and retains that tag only for stale rejection.
  The initial C5 packet later selects a differently named C1- and C3-compatible
  product; Native ABI major 2 and `ExecutionWordV1` remain reservations rather
  than inferred values. No wildcard, compatibility range, or placeholder
  statepoint fingerprint can construct a product. The rejection-only compiler
  audit is evidence, not product identity.
- `artifact-key-v2` is the first persistent key that can carry the exact closed
  product. `artifact-manifest-v1` embeds that complete key and separately owns
  one `ArtifactAbiRequirements` provider-prefix record. Exact product equality
  precedes every runtime, code, or frame provider-prefix check.
- `TextArtifactDescriptor` is a VM-neutral declared ledger with canonical
  manifest and key bytes, closed placements, and exact requested-byte
  equations. It owns no map and proves no physical extent, content,
  protection, or lifetime.
- `TextArtifact` owns by value one immutable text map and an optional immutable
  material map, its closed local direct-relocation graph, exact page and
  metadata ledger, and typed platform-unwind disposition. It remains
  VM-neutral and distinct from source, product, generation, and binding
  identity. It exposes checked offsets and leases, not raw pointers.
- `CommittedGenerationSeal` is owned by the code server and exists only after
  the complete coordinated load transaction succeeds: prevalidation and
  staged-token checks, code-server commit and generation NIF bookkeeping,
  dispatch registration while retaining the code-server lock, VM
  module-generation increment, and code-cache epoch bump. The code server owns
  the resulting generation capability, lifecycle,
  and exact module/literal owner.
- `BindingOpen` is a non-cloneable, single-use C4 capability minted later by
  the service for one directory entry, exact code-server generation
  capability, publication route, and open identity. Consuming it revalidates
  exact product, runtime fingerprints, provider prefixes, generation
  lifecycle, and route before atomically publishing one complete
  `CodeBinding`. That binding leases the code-server-owned literal owner and
  compatible text; it owns imports, helpers, dispatch, epochs, and statepoint
  schema. A compile request or service row carries no generation, literal, or
  publication authority.
- `CodeBindingLease` is the C5 lifetime capability retained by an active frame,
  helper call, statepoint, parent continuation, suspended continuation, typed
  exit, re-entry, or exact literal-generation user. A raw address, `Arc` to an
  unrelated owner, epoch value, module-table snapshot, or service counter is
  not this lease. The activation or continuation owns it, not the service.
- `LegacyPerHookBindingV1` names the current aggregate of per-hook `JitCache`,
  `CompiledFunction`, private ABI 1.2 contexts, retained-static binding,
  `PublishedNativeTarget`, dispatch publication, raw-address recovery, and
  retirement backstops. It is a deletion classification, not a new type.

`BindingOpen` must distinguish current external publication from exact old-code
local execution. A current external target cannot be minted from an old frame.
An explicitly eligible old local generation cannot be mistaken for current
dispatch. Pending, incompletely committed, aborted, replaced, purging, and
retired generations never receive the capability.

The exact product, key-v2, manifest-v1, and static catalog-selection work does
not itself prove any ADR 0044 packet. Separate inactive P1 and P2
implementations now prove safe loading, map ownership, artifact sealing, and
final-owner reclaim. The unreachable P3 proof now adds VM-local store
ownership without a production request. The P4 code-server generation seal is
implemented, but capability-keyed service binding publication remains absent.
Linked process-image text stays in
`LegacyPerHookBindingV1`
only in the current pre-5b era. Slice 5b makes it incapable of publication; a
later AOT object needs independently owned backing and the new product before
the service may bind it.

## Source, commit, and entry routes

### N01: synchronous and asynchronous BEAM loading

- Frontier: `TRIGGER`.
- Evidence: [`load_beam`, `parse_beam`, `ModuleRepr`, `BeamSourceIdentity`,
  `RawBeamSha256`, and `LoadedModuleInfo`](../../../crates/dreamvm-loader/src/lib.rs),
  plus [`load_beam_file`](../../../crates/dreamvm-code-server/src/async_loader.rs).
- Current authority: `dreamvm-loader` validates bytes and names exact raw input;
  the async wrapper only reads and parses. Neither owns callable generation
  commitment or native publication.
- Identity: product none; source exact raw SHA or explicit synthetic identity;
  text none; VM/generation none.
- C4/C5 destination: preserve this as source admission. Pass its exact source
  identity into product selection and compilation. Source admission cannot
  create `CommittedGenerationSeal` or `BindingOpen`; those remain downstream
  of the complete coordinated load transaction.
- Fail closed: malformed input, fabricated raw identity, or source mismatch
  cannot request a product or binding. Loader success alone never authorizes
  native publication.
- Deletion prerequisite: no deletion. Remove any future shortcut that treats
  `ModuleRepr` or `DreamModule` possession as publication authority.
- Multi-VM/density risk: source values are VM-neutral and shareable. Treating
  them as generation identity would alias equal bytes loaded in different VMs.

### N02: code-path and boot-image preparation

- Frontier: `TRIGGER`.
- Evidence: [`CodePath` and `ResolvedModule`](../../../crates/dreamvm-code-server/src/code_path.rs),
  and [`PreparedResolvedModule`, `prepare_resolved_module`, `prepare_fallback`,
  and `prepare_raw`](../../../crates/dreamvm-code-server/src/boot_image_admission.rs).
- Current authority: `dreamvm-code-server` resolves bytes or a pre-lowered boot
  candidate. Preparation deliberately precedes the ordinary stage and commit
  path.
- Identity: product none; a boot-image lowering key is preparation evidence, not
  `NativeExecutionProduct`; source carries exact raw identity when available;
  text none; VM/generation none.
- C4/C5 destination: keep preparation publication-free. The selected candidate
  must enter N03 and then complete N04 or N05 before a
  `CommittedGenerationSeal` can exist. On a later publication request, the
  service may open a binding only from that exact code-server capability.
- Fail closed: a stale boot image, fallback mismatch, absent source, or rejected
  parse remains bytecode preparation or failure, never retained-text selection.
- Deletion prerequisite: no deletion. Prove every boot and preloaded route
  converges on the same committed-generation transaction.
- Multi-VM/density risk: pre-lowered data can be shared, but VM-local literals
  and generation authority cannot be cached in the boot-image product.

### N03: code-server stage, commit, abort, and lookup

- Frontier: `TRIGGER`; the current registry owns a durable, unissued
  postcommit generation seal but has no route that can open or publish a native
  binding. The code server never mints `BindingOpen`.
- Evidence: [`PendingModule`, `StagedModuleToken`, `ModuleEntry`,
  `ModuleGeneration`, `CodeServer::stage_module`,
  `CodeServer::commit_staged_modules_for_publication`,
  `CodeServer::finish_generation_publication`,
  `CodeServer::commit_staged_module`, `CodeServer::abort_staged_module`,
  `CodeServer::load_module`, `CodeServer::ensure_loaded`, and
  `CodeServer::lookup_current`](../../../crates/dreamvm-code-server/src/registry.rs).
- Current authority: the move-only `StagedModuleToken` authorizes finalization
  of one pending candidate in one code server. The publication-aware commit
  prevalidates a complete batch, reserves exact native generation records and
  container capacity, allocates complete-batch metadata before any NIF row is
  opened, and returns one non-cloneable receipt after interpreter commit. A
  precommit failure rolls back opened resource rows and terminal-aborts each
  exact candidate whose offered token was consumed, without touching a newer
  candidate behind a stale token. The code-server entry strongly owns the
  exact prepared record while the receipt holds only a weak one-shot reference.
  Receipt drop, route change, and teardown therefore fail closed without
  receipt pinning or same-module-allocation ABA. Only exact postcommit
  finishing stores the sole seal in `ModuleEntry`; no public operation
  extracts it.
- Identity: product none; source is inside `DreamModule`; text none;
  VM/generation is the code-server-owned exact record paired to one retained
  module owner and a checked current, old, replaced, purging, or retired
  lifecycle. Equal source in one or two VMs does not merge records.
- C4/C5 destination: retain the current seal transaction. A later exact record
  and lease handoff lets the VM-local service mint and consume `BindingOpen`
  without a name-based take method. Lookup continues to return code, not
  publication authority.
- Fail closed: wrong code server, stale token, pending `on_load`, NIF load in
  flight, abort, incomplete coordinated publication, generation exhaustion,
  and current/old role mismatch cannot create a seal. Generation and lifecycle
  exhaustion are typed, nonwrapping terminals. Shutdown currently leaves only
  inert code-server state; the later service directory must close open
  admission before any such record can bind.
- Deletion prerequisite: retain stage, publication-aware commit, and exact
  seal finishing. Delete remaining native callers' source/epoch inference only
  after the service binding transaction consumes the sealed generation through
  an exact nonforgeable handoff.
- Multi-VM/density risk: equal source and equal numeric generations in two code
  servers must remain distinct. One compact generation record per sealed
  current or old module, plus each bounded pre-reserved postcommit batch member,
  is the density target.

### N04: explicit `code` operations

- Frontier: `TRIGGER`.
- Evidence: [`CodeServiceOperation` and `CodeService`](../../../crates/dreamvm-interp/src/code_service.rs),
  [`Dispatcher::normalized_code_service_operation`](../../../crates/dreamvm-interp/src/lib.rs),
  and [`SchedulerCodeService::submit`, `prepare_operation`,
  `Scheduler::drive_code_operations`, `apply_prepared_code_operation`,
  `install_single_code_operation`, `install_ensure_many`, `install_atomic`, and
  `install_finish_loading`](../../../crates/dreamvm-sched/src/code_service.rs).
- Current authority: scheduler code-service coordination prepares candidates,
  stages them, runs `on_load`, reserves the complete generation batch, commits
  code-server state, publishes scheduler dispatch, increments the VM module
  generation, bumps the cache epoch, and consumes the receipt into exact
  code-server seals while retaining the code-server lock.
- Identity: product none; source exact in each candidate; text none;
  VM/generation is retained in private code-server records and never returned
  to the scheduler or reconstructed from staged tokens.
- C4/C5 destination: preserve this exact seal point. Native compilation may
  start early, but the future service mints `BindingOpen` from an exact
  code-server record only on a later publication request.
- Fail closed: partial batch commit, failed `on_load`, stale candidate, sticky
  code, native-import rejection, dispatch failure, missing generation increment,
  or missing epoch bump leaves no seal and publishes no generated target.
  Shutdown has no generated consumer in this slice.
- Deletion prerequisite: the split commit-plus-later-inference bridge is closed
  for these operations. Delete later source or epoch inference after the exact
  record handoff reaches the service directory.
- Multi-VM/density risk: batch loading must not create one host-global binding
  domain. Temporary products need bounded ownership and failed batches release
  all unpublished state.

### N05: automatic loading and single-flight finalization

- Frontier: `TRIGGER`.
- Evidence: [`AutoloadCoordinator`, `FlightId`, and `HookFinalization`](../../../crates/dreamvm-sched/src/autoload.rs),
  plus [`prepare_autoload_module`, `Scheduler::request_module_autoload`,
  `submit_autoload_preparation`, `commit_autoload_candidate`, and
  `publish_current_code_server_module`](../../../crates/dreamvm-sched/src/run_loop/module_load.rs).
- Current authority: the scheduler deduplicates preparation, uses N03 for a new
  candidate, then publishes the current module into scheduler dispatch. The
  new-candidate path retains its exact commit receipt and finishes the seal only
  after dispatch, module-generation, and epoch publication. An
  existing-current compatibility path can publish bytecode dispatch, but it
  cannot reconstruct a dropped or raw receipt and therefore creates no seal.
- Identity: product none; source exact or synthetic in `DreamModule`; text none;
  VM/generation is a durable private code-server record, while the autoload
  flight and numeric epoch remain non-authoritative coordination state.
- C4/C5 destination: preserve the newly committed seal path. The service later
  mints the role-typed `BindingOpen` from an exact record handoff. Existing
  current code without that record remains unable to publish generated text.
- Fail closed: losing a flight, failed `on_load`, candidate replacement, NIF
  interception not ready, incomplete dispatch registration, missing generation
  or epoch publication, or current lookup change permits bytecode fallback only
  and creates no seal. Shutdown has no generated consumer in this slice.
- Deletion prerequisite: current-module mirroring is no longer native
  authority. Keep it bytecode-only until a later exact record handoff can ask
  the service for a binding open.
- Multi-VM/density risk: single-flight state is VM-local. Products may be
  deduplicated later, but waiters cannot share VM generation or binding state.

### N06: scheduler module-registry and direct assembly publication

- Frontier: `TRIGGER`.
- Evidence: [`ModuleRegistry::register`, `ModuleRegistry::remove`, and
  `commit_etf_entries_for_modules`](../../../crates/dreamvm-sched/src/module_registry.rs),
  plus [`Scheduler::register_module`, `try_register_module`,
  `try_register_dispatch_only_module`, and
  `unregister_module`](../../../crates/dreamvm-sched/src/beam.rs), and the
  construction-only embedded-support join in
  [`Environment::new`](../../../crates/dreamvm-sched/src/environment.rs).
- Current authority: scheduler construction admits the fixed BEAM-visible
  embedded support set into its fresh CodeServer with the exact dispatch
  `Arc`s before publication. Public scheduler registration likewise first
  admits the exact lowered module into the CodeServer callable-generation
  registry, then publishes the same `Arc` into the ETF and dispatch mirrors
  while retaining the registry lock. Transactional runtime loading consumes
  the sole private mirror only after its CodeServer commit. The internal
  `dreamvm_fiber` trampoline remains the sole non-CodeServer dispatch-only
  module. Module generation and `CodeLoadEpoch` counters follow successful
  mirror publication.
- Identity: callable VM/generation identity is the CodeServer's nonwrapping
  record and dispatch retains its exact module `Arc`; source identity remains
  exact or synthetic in the module. Native product and text identity remain
  absent because this path does not create a `CommittedGenerationSeal`.
- C4/C5 destination: a later complete native publication transaction must bind
  the callable record to `CommittedGenerationSeal` authority or prove direct
  assembly statically incapable of native publication. Joined callable and
  dispatch publication does not itself grant `BindingOpen`.
- Fail closed: strict-import rejection or an occupied old callable slot leaves
  CodeServer, ETF, and dispatch unchanged. A bare `Arc<DreamModule>`, ETF
  registration, or epoch bump still cannot create a native seal.
- Deletion prerequisite: keep the joined public producer and sole private
  transaction mirror exact until native publication consumes the same
  generation record. Keep snapshot publication for bytecode dispatch.
- Multi-VM/density risk: equal modules and equal epoch numbers occur naturally
  in different schedulers and VMs. Duplicating binding state per snapshot would
  scale with scheduler count.

### N07: low-level `Vm` facade entry

- Frontier: `TRIGGER`.
- Evidence: [`Vm::load`, `Vm::load_bytes`, `Vm::call`, `Vm::run_scheduled`, and
  the private module seed`](../../../crates/dreamvm/src/lib.rs).
- Current authority: `Vm::load` and `load_bytes` replace entries in a private
  module map and explicitly defer coordinated hot-code ownership to the code
  server. `Vm::call` is an interpreter-only convenience path. `run_scheduled`
  builds or reuses a scheduler and can reach the installed native hook.
- Identity: product none; source exact or synthetic in the seed; text none;
  VM/generation is facade instance plus map position, not a C4 record.
- C4/C5 destination: the synchronous interpreter path stays publication-free.
  Scheduled construction must admit seed modules through the same VM generation
  builder and complete coordinated load transaction as N03 through N06 before
  the code-server-owned capability exists. ADR 0050 keeps this low-level route
  interpreter-only in the first native packet, so it acquires no binding. A
  later admitted packet may request `BindingOpen` from the service with that
  exact code-server capability.
- Fail closed: a private seed map, rebuilt module table, or repeated scheduler
  construction never authorizes retained or dynamic native publication.
- Deletion prerequisite: delete the native-capable seed bypass after the VM
  builder owns exact generation creation. Keep the small interpreter facade if
  it remains explicitly native-incapable.
- Multi-VM/density risk: many `Vm` values can contain equal source and start at
  equal epochs. A process-global hook must not reuse one facade's bindings in
  another.

### N08: external fun decode, closure entry, and dynamic apply

- Frontier: `TRIGGER`.
- Evidence: [`resolve_wire_decoded_local_fun`, `ProcessImpl::setup_closure_entry`,
  `apply_fun_inner`, `prepare_apply2_dispatch`, and `inline_load_module`](../../../crates/dreamvm-interp/src/lib.rs).
- Current authority: local fun decode binds to a loaded module and lambda;
  external `fun M:F/A` and apply resolve through the process module table and
  can autoload current code. They do not publish native text directly, but the
  resulting call can enter the leaf-JIT hook.
- Identity: product none; source comes from resolved `DreamModule`; text none;
  VM/generation is closure/module ownership plus module-table snapshot and
  epoch, not a publication capability.
- C4/C5 destination: ADR 0050's first surface excludes local fun, external,
  and dynamic calls, so they stay bytecode-only after 5b. A later statepoint
  packet may let local fun execution borrow an exact service binding it
  captured and let external or dynamic calls request a service open from the
  code-server capability. Wire identity never mints native authority.
- Fail closed: absent module, stale captured local fun, old/current confusion,
  autoload failure, tracing takeover, or missing exact binding cannot enter
  generated text.
- Deletion prerequisite: remove module-table/source inference from hook entry
  after fun and apply dispatch carry exact generation roles and binding leases.
- Multi-VM/density risk: serialized fun identity is not a host-global text or
  binding key. Captured old generations require compact leases rather than a
  cloned cache or compiler per process.

### N09: erly substrate and Rust host apply

- Frontier: `TRIGGER`.
- Evidence: [`NodeSubstrate::request_apply`](../../../crates/dreamvm-node-substrate/src/lib.rs),
  [`HostOp::ApplyMfa`, `ApplyMfaNative`, and `ApplyFunNative`](../../../crates/dreamvm-node-substrate/src/host_op.rs),
  [`NativeCallbackHandle::request`, `apply`, `request_fun`, and `apply_fun`](../../../crates/dreamvm-node-substrate/src/native_callback.rs),
  and [`apply_host_apply_mfa`, `apply_host_apply_mfa_native`, and
  `apply_host_apply_fun_native`](../../../crates/dreamvm-sched/src/run_loop/drain.rs).
- Current authority: erly and Rust callers enqueue host operations. The
  scheduler resolves or autoloads the target and spawns an ordinary BEAM
  process. Native callback result routing is not generated-code publication.
- Identity: product none; source appears only after module/fun resolution; text
  none; VM/generation comes from the target scheduler at drain time but is not
  carried as C4 authority.
- C4/C5 destination: resolve inside the target VM. ADR 0050 keeps host entry
  interpreter-only in the first native packet, so it acquires no native
  binding. A later admitted packet may request the current external-call
  service binding keyed by the code server's sealed-generation capability.
  Host request tokens never authorize publication.
- Fail closed: closed VM, wrong VM, stale callback, unresolved fun, failed
  autoload, or missing committed binding runs bytecode or returns the typed host
  error.
- Deletion prerequisite: no host API deletion. Delete any special native
  publication branch after all host entry uses ordinary VM-local resolution.
- Multi-VM/density risk: host handles can coexist for many VMs. Process-global
  source, text, callback, or binding maps would break isolation and retain dead
  VMs.

### N10: spawn intent and apply trampoline

- Frontier: `TRIGGER`.
- Evidence: [`SpawnIntent::Mfa`, `BadArityFun`, and `BadFunTuple`](../../../crates/dreamvm-process/src/process.rs),
  plus [`spawn_apply_trampoline` and `drain_spawn_intents`](../../../crates/dreamvm-sched/src/run_loop/drain.rs).
- Current authority: process/scheduler code validates spawn intent, resolves
  current bytecode or fun state, and creates a process. The child later reaches
  ordinary call and JIT selection.
- Identity: product none; source is resolved at drain; text none; VM/generation
  is scheduler-local resolution, not durable native authority.
- C4/C5 destination: spawn remains data-only until current module resolution.
  ADR 0050 keeps spawn entry interpreter-only in the first native packet, so
  the child acquires no native binding. A later admitted packet may request a
  service entry keyed by the sealed generation's code-server capability through
  the same call transaction as any other process.
- Fail closed: malformed fun, bad arity, missing module, reload race, or VM close
  cannot transfer a native address or parent binding into the child.
- Deletion prerequisite: no spawn API deletion. Remove any cached raw native
  target after exact child-side binding acquisition exists.
- Multi-VM/density risk: spawn queues scale with process count. They must not
  retain compiler, text store, or full binding graphs per intent.

### N11: reload, delete, rollback, and purge

- Frontier: `RETIRE`.
- Evidence: [`CodeServer::delete_current`, `rollback_to_old`,
  `prepare_old_callable_purge`, `claim_hard_callable_purge`, and
  `complete_old_callable_purge`](../../../crates/dreamvm-code-server/src/registry.rs),
  [`CodeServer::commit_pending_on_load_for_publication`,
  `mark_pending_on_load_failed`, and
  `prepare_failed_on_load_purge`](../../../crates/dreamvm-code-server/src/registry.rs),
  [`Dispatcher::try_purge_orchestrate`, `splice_module_table`,
  `desplice_module_table`, `splice_and_track_loaded`, and
  `splice_autoloaded_module`](../../../crates/dreamvm-interp/src/lib.rs), and
  [`Scheduler::unregister_module`](../../../crates/dreamvm-sched/src/beam.rs).
- Current authority: code-server slots own current/old bytecode state; process
  scans gate purge; module snapshots and epochs remove current dispatch. The
  JIT reacts later by clearing whole per-hook caches.
- Identity: product and text are not consulted; source is carried by surviving
  modules; VM/generation is current/old position plus epoch and live frame
  references, without typed native leases.
- C4/C5 destination: the code server closes generation admission, marks the
  generation lifecycle purging, and removes current external dispatch. The
  service then closes the keyed binding and waits for exact active, helper,
  statepoint, exit, continuation, and literal leases before reclamation. An
  already issued open revalidates and fails consumption after that lifecycle
  transition.
- Fail closed: reload, rollback, delete, soft purge, hard purge, or tracing may
  never publish a late result over the new generation. Purge cannot reclaim
  text or binding context while a typed lease remains.
- Deletion prerequisite: delete epoch-only whole-cache retirement and process
  frame heuristics as native lifetime authorities after the exact quiescence
  matrix passes. Keep OTP bytecode purge semantics.
- Multi-VM/density risk: whole-cache clears cause recompilation and graveyard
  churn per scheduler. Exact leases must remain compact for many old-code frames
  and stopped processes.

### N12: module-keyed NIF registration is a separate boundary

- Frontier: `INERT` for generated text.
- Evidence: [`ModuleNifBinding`, `CodeServer::begin_module_nif_load`, and
  `CodeServer::finalize_module_nif_load`](../../../crates/dreamvm-code-server/src/registry.rs).
- Current authority: code-server generation state attaches Rustler resource and
  registration state to pending, current, or old bytecode. It does not accept a
  `JitModule` address, static AOT descriptor, or generated `NativeTarget`.
- Identity: no `NativeExecutionProduct`; host-linked NIF registration is a
  separate boundary; source is the owning BEAM wrapper generation; text is
  outside the generated-text owner; VM/generation is attached to code-server
  slots.
- C4/C5 destination: keep NIF registration outside `TextArtifact`. If a future
  adapter accepts generated text, that adapter becomes a new `OPEN` route and
  must require exact `NativeExecutionProduct`, a compatible `TextArtifact`, and
  service `BindingOpen` keyed by the code-server-owned
  `CommittedGenerationSeal`.
- Fail closed: NIF attempt identity cannot be reused as generated publication
  authority, and generated addresses cannot enter resource registration.
- Deletion prerequisite: no deletion. Preserve the boundary and share only the
  exact code-generation identity and typed runtime capabilities needed by both.
- Multi-VM/density risk: NIF resource sets are VM-local generation state. Folding
  them into a text artifact would retain VM resources across unrelated VMs.

### N13: process-global JIT factory installation

- Frontier: `OPEN` because it enables later publication with no VM authority.
- Evidence: [`LeafJitHook`, `LEAF_JIT_FACTORY`, `LEAF_JIT_HOOK`,
  `register_leaf_jit_factory`, and `with_leaf_jit_hook`](../../../crates/dreamvm-interp/src/lib.rs),
  plus [`initialize_runtime_support`](../../../crates/dreamvm-cli/src/lib.rs).
- Current authority: the CLI installs one process-global first-wins factory.
  Each thread lazily owns one hook, compiler, and cache, independent of the VM
  that first calls it.
- Identity: product none at install; source none; text appears later in the
  thread-local compiler; VM/generation is supplied per call only as an epoch
  owner and module snapshot.
- C4/C5 destination: VM construction owns a VM-local text service and hook
  handle. Compiler selection receives a non-publishing compile request; actual
  publication asks the service for `BindingOpen` keyed by that VM's exact
  code-server `CommittedGenerationSeal`.
- Fail closed: a thread-local hook reused by another VM must not retain or
  select the prior VM's binding or static cache. A factory without a live VM
  owner cannot publish.
- Deletion prerequisite: remove the process-global first-wins factory and
  implicit thread-local VM ownership after schedulers receive explicit VM-local
  native services.
- Multi-VM/density risk: per-thread hooks duplicate 1 GiB virtual code arenas,
  caches, static bindings, and slots. Sequential VMs on one thread retain the
  old arena until hook teardown or a later epoch identity sync.

## Product, binding, publication, cache, and retirement routes

### N14: static AOT projection and object emission

- Frontier: `INERT`.
- Evidence: [`StaticModuleArtifact`, `project_static_module_aot`,
  `emit_static_module_artifact`, and
  `emit_static_module_artifact_with_diagnostics`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: projection reports a value-only plan. Emission produces an
  object plus `artifact-manifest-v1` after backend finalization. Its embedded
  artifact-key-v2 names exact `LegacyOwningAbi12`; neither route registers or
  invokes linked text.
- Identity: product is exact `LegacyOwningAbi12`; source is exact raw BEAM;
  text identity names object contents, not independently owned runtime
  executable pages; VM/generation none. Compiler, target, ABI, definition,
  material, and object facts remain useful evidence but do not establish
  runtime text or generation identity.
- C4/C5 destination: retain exact-product key-v2/manifest-v1 emission as
  source and product evidence. Linking alone cannot establish a
  `TextArtifact`; a later retained-static backing must independently own its
  mapping and satisfy ADR 0044 without smuggling in an unselected runtime
  loader.
- Fail closed: the public projection and emission seams accept one decoded
  artifact-key-v2 value and compare every dimension with the current provider
  tuple before planning, including when no definition is admitted. Synthetic
  source, source disagreement, or any closed-dimension mismatch is a typed
  emission error. Object digest disagreement or invalid manifest inventory is
  fatal rather than a fallback product.
- Deletion prerequisite: keep projection and emission. Delete duplicated live
  and object product schemas only after both backends emit the same exact closed
  product and descriptor authority.
- Multi-VM/density risk: immutable products may be shareable later. They must
  not capture VM literals or force one linked copy per scheduler.

### N15: generated-release materialization and catalog generation

- Frontier: `INERT` until the generated executable installs the catalog.
- Evidence: [`materialize_static_application_artifacts`,
  `linked_static_artifacts`, `encode_static_artifact_link_plan`, and
  `generate_static_artifact_catalog`](../../../crates/dreamvm-cli/src/build_cmd.rs),
  plus [`register_static_artifacts`](../../../crates/dreamvm-cli/src/lib.rs).
- Current authority: the CLI writes exact object/manifest pairs, constructs a
  link plan, emits Rust descriptors for linker-retained entries/materials, and
  arranges process startup registration. Current products carry canonical
  artifact-key-v2 plus manifest-v1 and exact `LegacyOwningAbi12`. Equal
  duplicate exact-current registration plans fail assembly.
- Identity: source, key, and product build facts are exact; text becomes
  final-executable linked sections without an independent runtime text owner;
  VM/generation none until later catalog binding.
- C4/C5 destination: retain canonical exact-product materialization. The
  linked range stays in current `LegacyPerHookBindingV1` only until 5b makes it
  nonexecutable. It cannot enter the P1 through P4 path until a conforming
  independently owned backing exists under the new product. Catalog validation
  remains evidence, not a text lease.
- Fail closed: `artifact-key-v1` is inactive typed fallback. Absent, stale,
  unsupported product/target, and runtime-fingerprint mismatch remain typed
  non-native fallback. Incomplete or malformed exact-current
  `artifact-key-v2` materialization, digest disagreement, missing symbol,
  invalid link plan, or duplicate exact current identity is fatal before
  startup registration.
- Deletion prerequisite: replace generated raw function descriptors only after
  the executable can register validated text owners and descriptor ranges.
- Multi-VM/density risk: the final ELF text is naturally process-shared, but the
  current process-lifetime ownership cannot retire unused products and must not
  imply shared VM bindings.

### N16: static artifact registration plan and validation

- Frontier: `INERT`.
- Evidence: [`StaticArtifactRegistrationPlan`, `StaticEntryDescriptor`,
  `StaticMaterialDescriptor`, `StaticArtifactRegistration`, and
  `ValidatedStaticArtifactRegistration`](../../../crates/dreamvm-native-code/src/registration.rs),
  plus [`PersistentArtifactKey`](../../../crates/dreamvm-native-code/src/artifact.rs)
  and [`ArtifactManifest`](../../../crates/dreamvm-native-code/src/manifest.rs).
- Current authority: `dreamvm-native-code` validates data-only manifest,
  entry, material, and artifact relationships. It classifies the stable key
  prefix before complete exact-current validation, requires exact
  `LegacyOwningAbi12`, compares every key dimension with one complete selected
  provider tuple, and only then checks the manifest requirements against the
  concrete runtime, code, and frame prefix headers. A
  `StaticEntryDescriptor` contains a linked `NativeEntry`, but validation alone
  does not create a VM binding.
- Identity: source, artifact-key-v2, and product facts are exact; text is a
  linked function address without an owner identity or lease; VM/generation
  none.
- C4/C5 destination: retain exact-product-before-prefix validation. A future
  nonlegacy registration exposes definitions only through a compatible
  independently owned `TextArtifact`; the current linked descriptor cannot
  construct one from its raw entry.
- Fail closed: `artifact-key-v1`, absent, stale, inactive, unsupported-product,
  complete-dimension mismatch, and provider incompatibility are typed
  non-native fallback without a partial registration. Malformed canonical
  bytes, digest disagreement, missing or dangling inventory, or duplicate exact
  current catalog/artifact/definition identity is fatal even when duplicate
  bytes match.
- Deletion prerequisite: keep backend-neutral validation. Remove raw
  `NativeEntry` exposure from registration after definitions resolve through a
  text-owner handle and definition offset.
- Multi-VM/density risk: validated descriptors are shareable. Embedding a VM
  binding or retaining one per scheduler would defeat that property.

### N17: process-global retained static catalog installation

- Frontier: `OPEN` because callable linked addresses become discoverable
  without text-owner or VM-generation authority.
- Evidence: [`install_linked_static_artifacts`, `LINKED_STATIC_ARTIFACTS`,
  `StaticArtifactCatalog::reconcile`, and
  `linked_static_artifacts`](../../../crates/dreamvm-jit-cranelift/src/static_catalog.rs).
- Current authority: one process-global first-wins catalog validates descriptors
  against the generated executable's complete runtime identity and concrete
  ABI provider tuple before indexing registrations by raw BEAM SHA. Claimed
  helper and BIF fingerprints are replaced with the live executable
  inventories. It admits exact-current key-v2 registrations, retains fixed-size
  source-addressed typed candidate fallback, and rejects malformed or duplicate
  exact-current registrations. Each new hook reconciles its own scheduler-local
  catalog view.
- Identity: source and product are exact for admitted registrations; text is a
  linked process-lifetime address; VM/generation none at installation.
- C4/C5 destination: retain exact-product-before-prefix catalog validation.
  The process-global linked entry stays legacy until a separate conforming
  backing exists. VM hooks eventually receive text/product handles rather than
  a process-global raw catalog and still need the sealed generation's
  `BindingOpen`.
- Fail closed: `artifact-key-v1` and absent, stale, inactive, unsupported
  product, complete-dimension mismatch, or provider-incompatible candidates are
  typed non-native fallback. Malformed or digest-inconsistent exact-current
  `artifact-key-v2` plus `artifact-manifest-v1` inventory and duplicate exact
  current catalog, artifact, or definition identities are fatal before any VM
  observes the catalog.
- Deletion prerequisite: delete the raw process-global descriptor inventory
  after exact-product text registration and VM-local lookup provide the same
  generated-release behavior.
- Multi-VM/density risk: equal source across VMs intentionally finds one product,
  but current global state has process-lifetime retention and no VM shutdown
  boundary. Per-hook reconciliation duplicates maps.

### N18: retained static reconciliation, materialization, and publication

- Frontier: `OPEN`.
- Evidence: [`StaticArtifactCatalog::bind_entry` and `materialize_definition`](../../../crates/dreamvm-jit-cranelift/src/static_catalog.rs),
  plus [`CraneliftLeafJit::install_static_entry`, `static_entries`, and
  `static_fallbacks`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: binding checks exact raw source, current module-table
  equality, BIF fingerprint, manifest graph, and epoch before and after a
  publication loop. It rebuilds VM-local materials and `CodeBinding` values,
  then installs static entries and eligible dispatch targets inside
  `LegacyPerHookBindingV1`. Candidate-level key, target, compiler, codegen,
  helper, and BIF incompatibility stays non-native while preserving the
  ordinary dynamic JIT policy.
- Identity: source and `LegacyOwningAbi12` product are exact; text is a linked
  `NativeEntry` retained by the executable, not a text lease; VM/generation is
  inferred from module-table source equality,
  `Arc<CodeLoadEpoch>` identity, and numeric epoch.
- C4/C5 destination: retain exact-product-before-prefix resolution, acquire a
  compatible `TextArtifact`, then request role-typed `BindingOpen` from the
  service using the exact code-server `CommittedGenerationSeal`. Lease the
  exact code-server-owned literal owner and compatible text, then materialize
  imports, helpers, dispatch, and statepoint schema inside one atomic binding
  transaction and give the selecting activation or continuation its
  `CodeBindingLease`.
- Fail closed: `artifact-key-v1`, absent, stale, inactive, unsupported product,
  complete-dimension mismatch, and provider incompatibility are typed
  non-native fallback. Malformed or duplicate exact-current `artifact-key-v2`
  plus `artifact-manifest-v1` claims are fatal. Staged, incompletely committed,
  synthetic, old-as-current, and BIF mismatch use the non-suppressing candidate
  path, preserve ordinary dynamic hotness, and publish no retained target.
  Epoch movement, tracing rejection, generation retirement, or shutdown also
  publishes no retained target.
- Deletion prerequisite: delete source-equality and double-epoch publication as
  authority after the exact binding transaction proves retained ordinary,
  recursive, fused, reload, old-code, and two-VM cases.
- Multi-VM/density risk: VM-local materials are rebuilt per hook and static
  bindings are retained per scheduler. The target keeps one binding graph per
  VM generation, shared across that VM's schedulers.

### N19: ordinary JIT compiler entry points

- Frontier: `OPEN` because successful compilation immediately reaches N20.
- Evidence: [`JitCompiler::compile_function`,
  `compile_function_with_diagnostics`, `compile_function_with_ext_diagnostics`,
  `compile_function_with_ext`, and `compile_process_function`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: a per-hook `JitCompiler` owns one Cranelift `JITModule` and
  its executable arena. Public compile methods accept a `DreamModule` and MFA,
  with no VM generation or publication capability argument.
- Identity: product is the implicit `LegacyOwningAbi12` bridge rather than a
  typed `NativeExecutionProduct`; source is raw or synthetic module identity;
  text is finalized in the per-compiler arena; VM/generation none at the API
  boundary.
- C4/C5 destination: split compile from publish. Compile returns only a
  VM-neutral text candidate carrying exact `NativeExecutionProduct` identity
  (`LegacyOwningAbi12` for the only current pre-5b executable path), or typed
  rejection. Independently owned text becomes `TextArtifact`. A caller
  separately asks the service for `BindingOpen` from an exact code-server
  capability; diagnostic and test compilation receives no publication
  capability.
- ADR 0044 boundary: P1 emits each complete graph through the existing
  `ObjectModule` seam, safely validates the exact current object subset, and
  moves separate sealed text and material maps by value into the P2 artifact.
  The unreachable P3 worker can retain it in one bounded store shared by this
  VM's schedulers. Its private request is not connected to these current
  production entry points, so no map clone or pointer escapes construction and
  no duplicate build runs beside the legacy hook.
- Fail closed: backend panic, unsupported IR, poisoned compiler, invalid target,
  unavailable independent text owner, or missing complete C5 descriptor cannot
  produce callable text.
- Deletion prerequisite: replace APIs returning publication-ready
  `CompiledFunction` after every live and object caller consumes exact product,
  text-owner, and explicit publication roles.
- Multi-VM/density risk: each scheduler currently reserves a 1 GiB virtual arena
  and recompiles equal source. The selected first owner compiles once per VM and
  shares text across its schedulers.

### N20: finalization and `publish_compiled`

- Frontier: `OPEN`.
- Evidence: [`finalize_definitions_checked`, `compile_one`,
  `compile_process_one`, `compile_one_ext`, `compile_scc`,
  `compile_fused_non_tail_direct_scc`, `compile_fused_non_tail_shared_scc`,
  `compile_fused_tail_scc`, `build_native_target`, and
  `publish_compiled`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: each compile shape finalizes definitions, obtains raw
  entry pointers, constructs `NativeTarget`, and registers binding by address.
  `publish_compiled` receives no code-server or VM capability.
- Identity: product is implicit `LegacyOwningAbi12` and source is carried by the
  compiler/module; text is a raw arena address plus `FuncId`; VM/generation
  exists only in caller-built context and epoch owner, not in publication
  admission.
- C4/C5 destination: all compile shapes converge on one finalized immutable
  text handoff carrying exact `NativeExecutionProduct`. Only the central C4
  consumer may pair its `TextArtifact` with `BindingOpen` from the service,
  keyed by the exact code-server generation capability, and install dispatch.
  Compiler finalization itself remains incapable of publication.
- ADR 0044 boundary: P1 diverts the complete graph before this publication
  step, emits one object, inventories every allocated section, and accepts only
  `.text*`, `.rodata*`, and the exact local 32-bit PC-relative relocation
  subset. It rejects unsupported target-page or section alignment and bounds
  every four-byte relocation field against its source definition's `code_size`,
  source-section extent, and mapping-relative text-map extent before creating
  or writing a map. After mapping and before the first copy or write of any
  kind, it validates each actual map base against the target page alignment and
  every checked `base + section_offset` address against its section alignment.
  It relocates while read-write, seals text read-execute and material read-only,
  and drops object scratch. P2 validates the non-authoritative descriptor,
  then joins minimal page and section layout, every retained allocation and
  phase peak, all immutable draft coordinates, actual map lengths, material
  digests, patched bytes, and typed unwind disposition before constructing the
  private artifact. A real OS query, not a compiler counter, proves reclaim
  after the final artifact lease.
- Fail closed: no raw pointer enters a registry, cache, or dispatch table before
  exact product validation, independent text ownership, and binding-open
  consumption. A late result for a replaced or retired generation may enter a
  compatible text store but cannot publish.
- Deletion prerequisite: delete `publish_compiled`, direct raw-address
  registration, and per-shape publication after the finalized text handoff
  covers every ordinary, process-aware, recursive, and fused constructor.
- Multi-VM/density risk: per-shape publication creates duplicate text and
  binding graphs per hook. Central publication also avoids many independent
  backend lifetime assumptions.

### N21: hot late compilation in the leaf hook

- Frontier: `OPEN`.
- Evidence: [`CraneliftLeafJit::try_call`, `try_process_call`,
  `try_retained_process_call`, and `resume_native_recursion`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  entered through [`Dispatcher::try_jit_local_leaf`, `try_jit_ext_leaf`, and
  `resume_native_recursion`](../../../crates/dreamvm-interp/src/lib.rs).
- Current authority: hotness and cache state on one scheduler thread decide
  when to compile. The hook checks module-table currentness and epoch around
  retained binding, but dynamic compilation can complete after the request
  snapshot and publish through N20 before current-role selection is rechecked.
- Identity: product/source follow N19; text follows N20; VM/generation is an
  `Arc<CodeLoadEpoch>`, numeric epoch, module-table source comparison, and
  optional live-process context.
- C4/C5 destination: the hotness decision issues a non-publishing compile
  request. Completion asks the service for a fresh role-typed `BindingOpen`
  keyed by the exact code-server `CommittedGenerationSeal`; invocation
  acquires `CodeBindingLease`. Resume consumes the lease retained by the exact
  parked continuation.
- Fail closed: reload during compile, old frame requesting current dispatch,
  trace or debugger activation, persistent deopt, process-context rejection,
  VM shutdown, or stale resume cannot install or enter native text.
- Deletion prerequisite: delete late source/epoch inference after all hook
  paths accept exact binding roles and the stale-publication race matrix passes.
- Multi-VM/density risk: hotness, fallback, and compiled state are duplicated
  per scheduler. Moving work to one VM-local owner must avoid a lock or reference
  count on every hot call.

### N22: dynamic cache identity and selection

- Frontier: `OPEN`.
- Evidence: [`RuntimeModuleIdentity`, `CacheKey`, `cache_key_is_current`,
  `module_is_current`, `JitCache`, and
  `insert_compiled_with_siblings`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: raw source SHA or process-local synthetic generation plus
  MFA distinguishes cache entries. Current external selection compares the
  module table. Cache insertion retains compiled roots and recursion groups.
- Identity: product identity is not in the key; source identity is exact for raw
  modules; text is owned by the hook's compiler arena; VM/generation is absent
  from the key and inferred at selection.
- C4/C5 destination: key the text store by exact `NativeExecutionProduct` plus
  its VM-neutral compilation inputs, and key the binding table by exact VM
  generation plus role. Scheduler caches contain
  compact binding/entry handles, not text ownership.
- Fail closed: source equality across VMs, synthetic generation reuse, missing
  live module table, old/current role mismatch, product incompatibility, or
  retired binding cannot hit a callable entry.
- Deletion prerequisite: remove compiled text ownership and interpreter-only
  generation inference from `JitCache` after VM-local text and binding services
  expose compact lookup handles.
- Multi-VM/density risk: current cache, fallback maps, counters, and recursion
  roots scale per hook. Source-only keys would collide if moved host-global.

### N23: code context, materialization, helper, import, and literal binding

- Frontier: `OPEN`.
- Evidence: [`JitRuntimeCtx`, `JitCodeCtx`, `MaterializationStore`,
  `LocalContextBinding`, `CodeBindingSpec`, `CodeBindingGroup`, `CodeBinding`,
  and `PublishedNativeTarget`](../../../crates/dreamvm-jit-cranelift/src/context.rs).
- Current authority: `CodeBinding::batch` owns stable code contexts, runtime
  contexts, material stores, local-context addresses, epoch owners, dispatch
  slots, slot owners, and external binding edges. `CodeBinding` is only a group
  plus index and carries no explicit VM, committed module generation, product,
  or text identity.
- Identity: product and source implicit in the compiler caller; text is paired
  by raw entry address; VM/generation is an epoch owner plus caller-selected
  materials and slots.
- C4/C5 destination: make production `CodeBinding` the exact service binding
  keyed by a code-server generation capability. It owns import/export
  resolution, helper ABI, dispatch role, statepoint schema, and product
  definition, plus leases on the code-server-owned literal owner and compatible
  text. It owns neither generation lifecycle nor literal storage.
  `CodeBinding::batch` becomes an internal construction detail under
  `BindingOpen`.
- Fail closed: material decode, helper table, import role, local-context graph,
  epoch, schema, product, VM, or generation mismatch aborts the whole binding
  without exposing a `CodeCtx`.
- Deletion prerequisite: remove bare public context construction and external
  binding cycles after the central transaction builds complete graphs and typed
  leases cover every consumer.
- Multi-VM/density risk: boxes and `Arc` edges are duplicated per compiled entry
  and scheduler. Group sharing is useful, but exact per-generation materials
  must not be copied per process or confused across VMs.

### N24: dispatch slots and targets

- Frontier: `OPEN`.
- Evidence: [`DispatchSlot::install`, `install_target`, `reset`, and
  `clear_target_ptr_if`, plus `DispatchTable::install`, `install_target`,
  `reset_all`, and `clear_all_entries`](../../../crates/dreamvm-jit-cranelift/src/dispatch.rs),
  and [`NativeTarget`](../../../crates/dreamvm-native-code/src/abi.rs).
- Current authority: each hook owns address-stable atomic target/generation
  slots. Installation can resolve a raw pointer through the global registry or
  accept an `Arc<PublishedNativeTarget>`. Generation is the numeric code-load
  epoch.
- Identity: product/source absent from the slot; text is entry and context raw
  pointers retained by an `Arc`; VM/generation is an epoch number with no VM
  domain.
- C4/C5 destination: only the atomic consumer of a service-minted
  `BindingOpen` keyed by the code-server capability may install a
  role-compatible target. The slot retains a typed binding lease or stable
  trampoline, and current external dispatch validates exact VM generation
  without global lookup.
- Fail closed: raw-pointer-only install, epoch equality without VM equality,
  old-local target in current dispatch, purging binding, or shutdown resets to
  the interpreter trampoline.
- Deletion prerequisite: remove `DispatchSlot::install(code_ptr, generation)`
  and numeric-only generation after all callers install typed bound targets.
- Multi-VM/density risk: slots are never removed and scale per referenced MFA
  per hook. The VM-local design shares publication while keeping the hot slot
  load scheduler-local and reference-count free.

### N25: raw-address binding registry

- Frontier: `OPEN`.
- Evidence: [`binding_registry`, `register_binding`, `unregister_binding`,
  `registered_code_ctx`, and
  `registered_native_target`](../../../crates/dreamvm-jit-cranelift/src/context.rs).
- Current authority: one process-global mutex maps executable addresses to raw
  context and target pointers. Registration assumes live addresses never
  collide. Unsafe lookup reconstructs an `Arc` strong reference while holding
  the registry lock.
- Identity: product/source none; text identity is only process address;
  VM/generation none.
- C4/C5 destination: invocation and dispatch carry typed entry and binding
  handles directly. Optional diagnostics may index addresses as observations,
  but cannot recover lifetime or admission authority from them.
- Fail closed: an unregistered address, address reuse, concurrent retirement,
  missing binding lease, or VM mismatch cannot invoke or reconstruct an owner.
- Deletion prerequisite: delete the registry after every active frame, helper,
  dispatch slot, continuation, exit, and standalone test holds an explicit
  typed lease or is publication-disabled.
- Multi-VM/density risk: the global mutex is a fleet-wide coordination point;
  entries retain no VM key and grow with every live compiled entry.

### N26: dynamic graveyard and static demotion

- Frontier: `RETIRE`.
- Evidence: [`JitCache::retire_key`, `JitCache::clear`, the `retired`
  graveyard, `demote_recursion_set`, and
  `CraneliftLeafJit::demote_entry_set`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: demotion clears eligible dispatch and moves dynamic
  `CompiledFunction` owners into a graveyard until the next whole epoch clear.
  Static entries move into scheduler-local fallback state. Executable JIT text
  remains in `JITModule` until compiler drop.
- Identity: source-keyed cache entries and epoch group retirement; product/text
  have no independent retirement identities; VM/generation inferred from hook
  state.
- C4/C5 destination: close entry eligibility, then let binding and active lease
  counts govern reclamation. Text retirement follows the last compatible
  binding and active text lease, not a cache event.
- Fail closed: demoted or purging targets cannot re-enter through dispatch,
  resume, parent continuation, or raw address even while text remains alive.
- Deletion prerequisite: delete the graveyard after exact cross-call, active,
  suspended, exit, and statepoint leases prove quiescence under deopt and purge.
- Multi-VM/density risk: reload-heavy workloads retain whole binding graphs in
  every hook's graveyard, while executable bytes remain until arena teardown.

### N27: epoch invalidation and current selection

- Frontier: `RETIRE` and `OPEN` where a numeric epoch substitutes for binding
  authority.
- Evidence: [`CodeLoadEpoch`](../../../crates/dreamvm-interp/src/lib.rs),
  [`CraneliftLeafJit::sync_epoch`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  and module/epoch bumps in [`ModuleRegistry`](../../../crates/dreamvm-sched/src/module_registry.rs)
  and [`Scheduler`](../../../crates/dreamvm-sched/src/beam.rs).
- Current authority: an `Arc<CodeLoadEpoch>` distinguishes reused thread-local
  hooks by owner identity; a numeric value invalidates all dynamic and static
  cache state after any code change.
- Identity: product/source absent at invalidation; text remains arena-owned;
  VM/generation is owner pointer plus whole-VM counter, not exact module
  generation.
- C4/C5 destination: exact generation state closes and retires only affected
  bindings. Epoch remains a cheap guard and observation, subordinate to the
  durable binding transaction.
- Fail closed: equal numeric epochs in two VMs, wrap/exhaustion, missed bump,
  late compile, or owner replacement cannot preserve callable targets by
  counter equality alone.
- Deletion prerequisite: remove epoch as lifetime authority after exact binding
  invalidation covers reload, delete, rollback, purge, tracing, and shutdown.
  Keep a measured fast guard if it remains an optimization only.
- Multi-VM/density risk: whole-cache invalidation multiplies compile work and
  retained metadata by scheduler count. Exact module invalidation can reduce
  churn without adding per-call fleet coordination.

### N28: hook selection and native invocation

- Frontier: `OPEN`.
- Evidence: [`CraneliftLeafJit::try_call`, `try_process_call`, and
  `resume_native_recursion`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  implementing [`LeafJitHook`](../../../crates/dreamvm-interp/src/lib.rs).
- Current authority: the hook selects retained static or dynamic handles from
  scheduler-local maps and passes raw entry/context pairs into the invocation
  helper. Cache owners retain the binding indirectly during the synchronous
  call.
- Identity: product is implicit `LegacyOwningAbi12`; source is represented by
  the selected cache key; text by raw handle; VM/generation by current hook
  epoch and process context.
- C4/C5 destination: selection returns an entry under a borrowed
  `CodeBindingLease`. Native entry, helper, statepoint, unwind, yield, and resume
  keep or transfer that lease according to the C5 typed-exit protocol.
- Fail closed: no selected lease, tracing or debugger authority, stale epoch,
  wrong process context, old/current role mismatch, purging binding, or closed
  VM returns exact bytecode fallback before native entry.
- Deletion prerequisite: remove cache-owner-as-call-lifetime reasoning after
  synchronous and suspended invocation paths hold explicit leases.
- Multi-VM/density risk: one hook per thread duplicates selection maps. A compact
  scheduler-local entry cache may remain, but it cannot own text or full
  generation graphs.

### N29: standalone compile, cache, and invoke helper

- Frontier: `OPEN`.
- Evidence: [`run_or_interpret`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: in the default and legacy-native profiles, direct callers
  compile, insert into `JitCache`, and invoke native text without a live
  scheduler, code server, VM generation, or module table. This is useful for
  tests and benchmarks but is a publication bypass. The selected term heap
  profile omits the standalone route and retains only lowering and artifact
  inspection.
- Identity: product/source follow the compiler; text is per-compiler arena
  address; VM/generation explicitly absent.
- C4/C5 destination: either construct a real isolated VM generation and consume
  a service `BindingOpen` keyed by that generation's code-server capability,
  or use a diagnostic-only executor whose product cannot enter any production
  registry, dispatch table, or reusable cache. ADR 0050 excludes this route
  from the first native packet, so it remains production-incapable there.
- Fail closed: a context-free compile cannot publish a target that later becomes
  visible to a VM. Interpreter fallback remains valid.
- Deletion prerequisite: delete or narrow the production-visible standalone
  path after benchmarks and tests use explicit isolated-generation or
  publication-disabled harnesses.
- Multi-VM/density risk: each harness owns another large arena and global
  address-registry entries. Parallel tests amplify reserve and registry churn.

### N30: public raw-pointer execution and inert binding fallback

- Frontier: `OPEN`.
- Evidence: [`execute_jit` and `execute_jit_in_epoch`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  plus [`CodeBinding::inert` and `registered_code_ctx`](../../../crates/dreamvm-jit-cranelift/src/context.rs).
- Current authority: `execute_jit` accepts a raw pointer under a documented
  caller contract, recovers context through the global address map, and falls
  back to an inert binding when no registration exists. The internal helper
  transmutes and calls the entry.
- Identity: product/source absent from the API; text is caller-supplied address;
  VM/generation is optional epoch/process context and may be absent.
- C4/C5 destination: invocation accepts only a typed bound entry plus
  `CodeBindingLease`. A diagnostic raw executor must be isolated, exact-product
  validated, publication-disabled, and unable to recover production context by
  address.
- Fail closed: missing registry entry, inert context, mismatched module, absent
  lease, stale generation, or invalid ABI cannot call the pointer.
- Deletion prerequisite: delete inert fallback and the safe public raw-pointer
  signature after all callers use bound entry handles or isolated diagnostics.
- Multi-VM/density risk: raw pointers carry no VM domain and address lookup uses
  a global mutex. Inert fallback can hide a missing lifetime edge.

### N31: shared generated ABI and raw native target

- Frontier: `OPEN` at construction and call sites.
- Evidence: [`AbiHeader`, `NativeFrame`, `RuntimeCtx`, `CodeCtx`, `NativeEntry`,
  and `NativeTarget`](../../../crates/dreamvm-native-code/src/abi.rs).
- Current authority: the backend-neutral crate defines layout/version checks
  and the unsafe generated entry type. `NativeTarget` atomically pairs entry and
  context but owns neither text nor binding lifetime.
- Identity: current ABI version and layouts belong to `LegacyOwningAbi12`, but
  `NativeTarget` represents no `NativeExecutionProduct`, source, text owner, or
  VM generation.
- C4/C5 destination: keep the private generated ABI distinct from publication.
  A typed bound-entry owner contains target, exact product and artifact-local
  definition, text lease, and `CodeBindingLease`; raw target is borrowed only
  within that owner.
- Fail closed: ABI/layout/helper/schema mismatch or missing owner prevents target
  construction and native entry.
- Deletion prerequisite: no ABI deletion is implied. Remove freestanding
  `NativeTarget` publication after every constructor requires the owner type.
- Multi-VM/density risk: the two-word target is a useful hot-path shape. Adding
  full ownership to every call would hurt density, so ownership belongs in the
  retained binding and invocation lease, not copied into the target.

### N32: generated shims, helpers, imports, literals, and statepoint context

- Frontier: `OPEN` because current generated calls borrow raw frame/context
  pointers without a typed binding lease.
- Evidence: [`runtime_helper_bindings` and the generated ABI shims](../../../crates/dreamvm-jit-cranelift/src/shims.rs),
  [`NativeHelper`, `RuntimeHelperBinding`, and
  `validate_runtime_helper_table`](../../../crates/dreamvm-native-code/src/helper.rs),
  and the material/context owners in
  [`context.rs`](../../../crates/dreamvm-jit-cranelift/src/context.rs).
- Current authority: a process-lifetime helper table resolves shim addresses;
  `JitCodeCtx` supplies material addresses, local contexts, slots, runtime epoch,
  and helper entries. BIF dispatch also reads the call-scoped `JitFrame` table.
  Current statepoint facts are not a runtime admission input.
- Identity: helper ABI and material ordinals are explicit; product is implicit
  `LegacyOwningAbi12`; source is implicit; text is raw generated/helper address;
  VM/generation is indirect in frame and context owners.
- C4/C5 destination: `CodeBinding` pins exact helper ABI, imports, the
  code-server-owned literal generation through a lease, dispatch, product
  definition, and verified statepoint schema. Helpers borrow
  `CodeBindingLease`; exits and suspension transfer it through typed C5
  records.
- Fail closed: helper table drift, missing import, stale literal generation,
  wrong local context, unverified statepoint, frame ABI mismatch, Rust panic, or
  binding retirement exits before generated control continues.
- Deletion prerequisite: replace uniform raw shim/context access only after the
  effect-classed helper ABI and descriptor-verified C5 vertical prove every
  effect and exit. Term and collector implementations stay with their owners.
- Multi-VM/density risk: material boxes, helper/context pointers, and external
  binding edges repeat per publication. Canonical product descriptors plus
  generation-local compact material owners avoid per-process duplication.

### N33: statepoint certificates are not publication admission

- Frontier: `INERT`.
- Evidence: [`StaticStatepointDescriptor`, `StatepointSchemaCertificate`,
  `BoundStatepointSchemaCertificate`, and
  `verify_statepoint_schema`](../../../crates/dreamvm-native-statepoint/src/lib.rs).
- Current authority: `dreamvm-native-statepoint` provides a data-only V1 static
  schema and verifier precursor. Production generated execution does not
  consume its certificate.
- Identity: schema/source instruction identity is explicit; product/text and VM
  generation are absent.
- C4/C5 destination: canonical compiler execution IR produces a versioned
  descriptor fingerprint. The selected execution product and artifact identity
  include it when required, binding verifies it, and C5
  runtime admission binds it to exact term/root/helper ABIs and generation.
- Fail closed: a certificate generated from test-only or self-certifying facts,
  schema mismatch, missing runtime binding, or incomplete root/effect proof
  cannot influence compile, bind, select, or invoke decisions.
- Deletion prerequisite: delete precursor and duplicate overlay representations
  only after one canonical owner feeds both AOT and JIT and the real runtime
  verifier.
- Multi-VM/density risk: static descriptors are VM-neutral and shareable.
  Runtime bound state must be compact and generation-local rather than copied
  into every stopped process.

### N34: native code and cache observation

- Frontier: `OBSERVE`.
- Evidence: [`NativeLiveCodeIndex`](../../../crates/dreamvm-native-code/src/live_code_index.rs),
  [`JitCodeObservation`](../../../crates/dreamvm-jit-cranelift/src/code_observation.rs),
  and compiler diagnostic records in
  [`compiler.rs`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Current authority: feature-gated diagnostics report finalized definitions,
  placement, compiler jobs, cache roots, binding groups, publications, and
  reclamation observations. They do not own the observed text or binding.
- Identity: source and text placement can be observed; current product remains
  the implicit legacy bridge rather than a typed `NativeExecutionProduct`;
  VM/generation is partial and diagnostic, never a capability.
- C4/C5 destination: counters and packets observe exact execution products,
  text owners, binding
  transactions, lease conservation, duplicate compile work, and retirement
  without participating in admission.
- Fail closed: missing observation is explicit unavailability, not permission.
  A recorder, counter, timestamp, or address row never mints `BindingOpen`.
- Deletion prerequisite: no required deletion. Retire duplicate probes after
  production owners expose equivalent load-tolerant counters.
- Multi-VM/density risk: disabled observation must remain immaterial. Enabled
  maps need bounded stopped-boundary collection and explicit VM attribution.

### N35: code-lifetime tournaments remain shadow-only

- Frontier: `OBSERVE`.
- Evidence: [`TextArtifactStore`, `TextArtifactRef`, binding tables,
  `ActiveFrameLease`, `SuspendedBindingLease`, exit/statepoint leases, and
  exact-generation leases](../../../crates/dreamvm-jit-cranelift/src/code_lifetime_tournament.rs).
- Current authority: the `code-lifetime-tournament` feature contains proof and
  measurement models. No production compiler, loader, cache, dispatch, or
  invocation route consumes them.
- Identity: the model exercises text and binding identities; it has no
  production source, executable text, VM generation, or generated entry.
- C4/C5 destination: promote proven invariants into production-owned types and
  tests, not by wiring the tournament itself into publication.
- ADR 0044 selection: the production store is VM-local. The shadow host store,
  mutex layout, cross-VM shared artifact `Arc`, and per-token `Arc` shape remain
  counterfactuals. The packet now owns the focused P1 through P4 evidence plan.
- Fail closed: enabling the feature cannot change runtime admission, cache
  selection, generated execution, or retirement.
- Deletion prerequisite: delete the tournament after real owners pass its lease
  conservation, stale publication, reload, purge, generation exhaustion, and
  multi-VM matrices.
- Multi-VM/density risk: leaving proof and production structures together would
  double metadata and create ambiguous authority.

### N36: hook, compiler, VM, and process shutdown

- Frontier: `RETIRE`, with an `OPEN` ownership gap.
- Evidence: [`JitCache::drop`, `CompiledFunction::drop`, `CraneliftLeafJit`, and
  `JitCompiler`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  thread-local hook ownership in
  [`with_leaf_jit_hook`](../../../crates/dreamvm-interp/src/lib.rs), and the
  process-global static catalog in
  [`static_catalog.rs`](../../../crates/dreamvm-jit-cranelift/src/static_catalog.rs).
- Current authority: cache drop clears dispatch cycles; compiled-function drop
  unregisters addresses; compiler drop releases its whole executable arena.
  Hook drop normally follows thread teardown, not one VM's shutdown. Linked AOT
  text and global catalogs live until process exit.
- Identity: product remains implicit `LegacyOwningAbi12`; dynamic text is tied
  to compiler lifetime and static text to process image; source remains in
  caches; VM/generation shutdown identity is not the owner of either text
  lifetime.
- C4/C5 destination: VM close rejects new compile and `BindingOpen` requests,
  removes eligible dispatch, waits for exact binding/activation/statepoint/
  continuation/exit leases, retires bindings, and reclaims VM-local text. Static
  product storage follows its explicit owner policy independently.
- Fail closed: shutdown, offline scheduler, late backend result, reused worker
  thread, or dropped VM cannot publish or invoke old bindings. Reclamation waits
  for typed leases, not merely cache drop.
- ADR 0044 order: close first drains P4 binding roots, then P3 store roots. A
  registered platform-unwind guard, if a future product has one, deregisters
  after the last code lease and before P1 unmaps the backing.
- Deletion prerequisite: remove implicit thread-local VM ownership, global
  address recovery, graveyards, and per-scheduler text after explicit shutdown
  and two-VM teardown tests pass.
- Multi-VM/density risk: sequential VMs can retain one thread's dynamic arena
  and static binding maps; linked products cannot be reclaimed before process
  exit. Explicit owners bound both costs.

### N37: aggregate `LegacyPerHookBindingV1` bridge

- Frontier: `OPEN` and `RETIRE`; this is the aggregate C0 bridge and C4
  deletion row.
- Evidence: [`JitCache`, `CompiledFunction`, retained-static maps, and
  `CraneliftLeafJit`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs),
  [`CodeBinding`, `PublishedNativeTarget`, and raw-address recovery`](../../../crates/dreamvm-jit-cranelift/src/context.rs),
  and [`DispatchTable`](../../../crates/dreamvm-jit-cranelift/src/dispatch.rs).
- Current authority: ADR 0042 names the existing per-hook aggregate
  `LegacyPerHookBindingV1`. It is a documentation classification, not a Rust
  type, new compatibility layer, or additional runtime owner. It remains the
  only current pre-5b executable binding path while the rest of C4 is
  incomplete. Slice 5b removes all of its production admission and invocation;
  it is never retained until every route gains a service binding.
- Identity: product is the implicit current `LegacyOwningAbi12` path, while
  retained static artifacts now carry that exact product in artifact-key-v2;
  source is raw or process-local synthetic identity; dynamic text is owned by
  each hook's `JITModule` and retained static text by the process image;
  VM/generation is inferred from module/source equality, epoch owner/value,
  cache, and context ownership rather than `CommittedGenerationSeal`.
- C4/C5 destination: after Slice 5b's interpreter-only interval and the
  completed C3 resident cutover, replace the aggregate for only ADR 0050's
  admitted surface with the new exact `NativeExecutionProduct`, independently
  owned `TextArtifact`, code-server-owned `CommittedGenerationSeal`, late
  route-typed service `BindingOpen`, exact generation-keyed `CodeBinding`,
  activation-owned leases, and consumed production `RunLease`. Every other
  route remains structurally interpreter-only. AOT joins only after a separate
  backing independently owns its text under that new product.
- ADR 0044 boundary: replacement proceeds through P1 safe object loading and
  map reclaim, P2 closed artifact seal, P3 bounded VM-local store, then P4
  consumption of the code-server generation capability into service binding
  publication. The current C4 A+B static selection alone crosses none of these
  boundaries.
- Fail closed: no component of the named bridge can mint a seal or open, certify
  product equality, or become a permanent compatibility exception. A stale,
  repeated, purging, retired, wrong-VM, or wrong-route open publishes nothing.
- Deletion prerequisite: Slice 5b deletes production admission and proves
  every inventory route publication-incapable. The later native switch proves
  the admitted local surface uses the real transaction and removes residual
  legacy source; it does not reopen excluded routes. Evidence covers current
  and old code, identical bytes loaded twice in one VM, identical text
  candidates in two VMs, reload, soft and hard purge, tracing, deopt, stale
  late compile, active helpers and statepoints, parent and suspended
  continuations, generation/open exhaustion, production `RunLease`, and
  shutdown with exact lease/text conservation.
- Multi-VM/density risk: per-hook arenas, caches, contexts, static bindings,
  dispatch slots, address rows, and graveyards multiply with schedulers and can
  outlive sequential VMs. Partial deletion would preserve both that cost and an
  ambiguous second lifetime authority.

## Unsafe and feature-gate register

These seams are already feature-gated or unsafe for concrete reasons. The C4
work must not broaden them. It should reduce the number of places that can turn
an address into callable code.

### U01: generated execution feature boundary

- Evidence: [`dreamvm-jit-cranelift` features and lint gate](../../../crates/dreamvm-jit-cranelift/Cargo.toml),
  [`#![cfg_attr(not(feature = "unsafe-jit"), forbid(unsafe_code))]`](../../../crates/dreamvm-jit-cranelift/src/lib.rs),
  and the CLI's default forwarding of
  [`unsafe-jit`](../../../crates/dreamvm-cli/Cargo.toml).
- Gate: current pre-5b `unsafe-jit`; the CLI default enables it and forwards it
  through the interpreter and scheduler only for `LegacyOwningAbi12`.
- Authority gap and fail-closed rule: feature enablement permits compilation of
  unsafe seams but grants no VM generation, binding, or invocation authority.
  The default-on evidence in
  [ADR 0024](../../decisions/0024-unsafe-jit-default-on.md) certifies only
  `LegacyOwningAbi12` inside `LegacyPerHookBindingV1`. Slice 5b ends that
  default-on execution era and makes all generated addresses noncallable.
- Closure: the minimum C5 packet names a distinct narrow per-crate feature for
  the new exact product after C1 and completed C3. ADR 0044's safe object
  loader and map seal add no feature and grant no callable authority. Every
  replacement unsafe ABI and invocation seam requires fresh
  [ADR 0009](../../decisions/0009-feature-gated-unsafe-performance.md) evidence.
  Initial activation is default-off; default-on status requires a separate
  explicit evidence-backed decision. A Cargo feature compiles the kernel but
  never substitutes for code-server binding or consumed `RunLease` admission.
- Risk: current pre-5b default-on CLI composition makes every `OPEN` route
  production-relevant even though safe default crate builds forbid unsafe
  code.

### U02: pointer-to-entry conversion

- Evidence: [`build_native_target`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Gate: `unsafe-jit` and local `allow(unsafe_code)`.
- Authority gap and fail-closed rule: transmuting a finalized address proves
  only the expected backend signature. It must follow exact
  `NativeExecutionProduct` validation and a live `TextArtifact`; it cannot
  publish without `BindingOpen`.
- Closure: one audited conversion from text-owner definition offset to borrowed
  `NativeEntry`; remove per-compile raw conversions.
- Risk: a wrong signature, stale arena address, or missing owner is immediate
  undefined behavior across every VM using the target.

### U03: raw entry invocation

- Evidence: [`execute_jit_in_epoch`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs)
  and [`NativeEntry`](../../../crates/dreamvm-native-code/src/abi.rs).
- Gate: `unsafe-jit` and local unsafe allowance.
- Authority gap and fail-closed rule: raw transfer of control must be dominated
  by ABI validation, text ownership, exact binding, process run authority, and a
  live `CodeBindingLease`.
- Closure: keep one small invocation kernel that accepts only the typed bound
  entry and lease; eliminate the public raw-pointer bypass.
- Risk: stale text, context mismatch, or cross-VM binding confusion can become
  use-after-free or silent wrong execution.

### U04: address-registry `Arc` reconstruction

- Evidence: [`registered_native_target`](../../../crates/dreamvm-jit-cranelift/src/context.rs).
- Gate: `unsafe-jit` and local unsafe allowance.
- Authority gap and fail-closed rule: incrementing a strong count from a stored
  raw pointer relies on registry locking and unregister ordering, not typed
  generation or text leases.
- Closure: delete after dispatch and invocation carry owned or borrowed typed
  handles directly.
- Risk: global synchronization, address reuse assumptions, and cross-VM
  attribution all converge in one unsafe operation.

### U05: compiled-function thread traits

- Evidence: unsafe [`Send` and `Sync` implementations for
  `CompiledFunction`](../../../crates/dreamvm-jit-cranelift/src/compiler.rs).
- Gate: `unsafe-jit` and local unsafe allowance.
- Authority gap and fail-closed rule: raw pointers remain valid only while the
  compiler arena and context owners live. Moving the wrapper cannot substitute
  for text and binding leases.
- Closure: replace raw-pointer lifetime reasoning with a text-owner handle whose
  thread guarantees are explicit and independently tested.
- Risk: moving a compiled wrapper across scheduler or VM owners can outlive the
  per-hook compiler that owns its code.

### U06: dispatch atomics and generated indirect calls

- Evidence: [`dispatch.rs`](../../../crates/dreamvm-jit-cranelift/src/dispatch.rs).
- Gate: callable portions require `unsafe-jit`.
- Authority gap and fail-closed rule: atomic pairing prevents torn entry/context
  values, but numeric epoch and retained `Arc` do not prove VM generation or
  publication role.
- Closure: retain the compact atomic hot path under typed install authority and
  binding leases; remove raw-address installation.
- Risk: a stale but internally consistent target can execute the wrong
  generation just as reliably as a correct one.

### U07: generated helper shims

- Evidence: [`shims.rs`](../../../crates/dreamvm-jit-cranelift/src/shims.rs).
- Gate: the unsafe implementations compile only with `unsafe-jit`; the module
  has a local unsafe allowance.
- Authority gap and fail-closed rule: raw frame/register/context dereferences,
  term moves, process effects, and exception extraction require exact frame,
  term, root, helper, statepoint, and binding authorities. Rust panic cannot
  unwind through generated frames.
- Closure: C5 replaces the uniform raw boundary with effect-classed helper ABIs,
  descriptor-selected publication, typed exits, and explicit leases.
- Risk: helper mistakes can corrupt one process or retain VM-local values. Broad
  helpers also increase call overhead and obscure the statepoint contract.

### U08: shadow and diagnostic feature boundaries

- Evidence: [`code-lifetime-tournament` and `test-observability`](../../../crates/dreamvm-jit-cranelift/Cargo.toml).
- Gate: explicit non-default library features, although CLI compositions may
  forward diagnostic features in test builds.
- Authority gap and fail-closed rule: shadow models and recorders cannot alter
  publication or invocation regardless of feature combination.
- Closure: promote schemas and invariants through production APIs, then delete
  shadow implementation; keep value-only observation separately gated.
- Risk: wiring proof structures into runtime would add metadata and create two
  competing lifetime authorities.

## Coverage and integration order

The records cover the requested frontier as follows:

- loader, code service, code server, boot image, ordinary explicit operations,
  autoload, reload, rollback, delete, and purge: N01 through N06 and N11;
- low-level VM, erly host apply, Rust callbacks, spawn intent, external fun
  decode, closure apply, and dynamic apply: N07 through N10;
- ordinary dynamic JIT and late compilation: N13, N19 through N22;
- retained/static AOT build, catalog, selection, and binding: N14 through N18;
- product registration, compiler finalization, dynamic cache, dispatch targets,
  raw-address registry, and graveyard: N16 and N20 through N27;
- materialization, literal, helper, import, local-context, and statepoint joins:
  N23, N31 through N33;
- native selection, standalone helpers, raw invocation, retained recursion
  resume, and generated ABI: N28 through N32;
- observation, proof-only lifetime models, shutdown, and aggregate legacy
  bridge deletion: N34 through N37; and
- unsafe generated ABI, publication, registry, dispatch, helper, and feature
  seams: U01 through U08.

The implementation order forced by this inventory is:

1. P1 diverts each complete compiler graph before N20 publication through the
   existing `ObjectModule` seam. It safely validates the exact current section
   and relocation subset, target-page and section alignments, actual mapped
   section addresses, and source-definition `code_size`, source-section extent,
   plus mapping-relative text-map bounds for every relocation field. The
   relocation plan closes before creating or writing a map. After mapping and
   before the first copy or write of any kind, P1 validates each actual map base
   against the target page alignment and every checked
   `base + section_offset` address against its section alignment. P1 builds
   separate text and material maps while read-write, seals them read-execute
   and read-only, retires object scratch, and proves failure cleanup and real OS
   reclaim.
2. P2 validates a declared `TextArtifactDescriptor`, then joins it to immutable
   draft facts and actual maps as an unpublished closed `TextArtifact`. The
   join covers checked minimal offsets, relocation closure, exact retained and
   phase-specific memory ledgers, material and patched bytes, typed
   platform-unwind disposition, and no public raw pointer. Compiler completion
   remains incapable of publication.
3. P3 introduces one bounded non-evicting VM-local text owner shared by
   schedulers. That unreachable ownership proof is complete. Moving dynamic
   lookup to product handles belongs to the later production switch, after P4
   and its prerequisites. Retained static lookup stays legacy until it has an
   independently owned backing.
4. P4's implemented first half creates and retains a code-server-owned
   `CommittedGenerationSeal` only after the complete commit, dispatch,
   generation-increment, and epoch-bump transaction. The remaining half lets
   the service build exact `CodeBinding` under late `BindingOpen`, owning
   imports, helpers, dispatch, statepoint schema, and product definition while
   leasing the code-server-owned literal owner and compatible text. Direct
   assembly enters the complete transaction or remains native-incapable.
5. After C1, completed C3 with production `RunLease`, and minimum C5, convert
   the admitted dispatch, cache selection, hook entry, helper calls,
   statepoints, exits, and continuations to activation-owned binding leases and
   consumed production `RunLease`. Keep every excluded route interpreter-only.
6. Close reload, old-code, purge, late-result, tracing, deopt, shutdown,
   generation-exhaustion, linked-AOT, dynamic-JIT, and two-VM matrices.
7. Delete raw-address recovery, inert binding fallback, graveyards,
   per-scheduler text ownership, process-global hook ownership, and any source or
   epoch inference still used as native admission.

The first implementation checkpoint is deliberately narrow: after step 2, the
new artifact path has no place capable of making generated text callable.
After step 4, the service may exist only as unreachable proof. Production
opens after C1, completed C3, and minimum C5, and rejects calls lacking the new
exact `NativeExecutionProduct`, a live `TextArtifact`, code-server capability,
the route's one-shot `BindingOpen`, an activation-owned binding lease, and a
consumed production `RunLease`. Those invariants prevent later cache,
statepoint, AOT, and JIT work from creating publication bypasses while C4 and
C5 converge.
