# Rustler compatibility

## Outcome

An existing high-level Rustler 0.37.4 NIF crate can use DREAM's `rustler`-named
source shim through the documented assembly workflow, with the same Rust source
tested against stock Rustler and DREAM. Every upstream surface is ultimately
classified as supported with evidence or permanently declined with a clear
compile-time diagnostic and migration path.

The authoritative item-by-item ledger and dependency notes live in the
[Rustler shim ledger](rustler-shim-ledger.md). The
[crate scope](../crates/dreamvm-rustler-shim.md) owns the current API contract,
and ADR 0025 owns the Rust-native boundary. This plan only fixes the program
order and completion bar.

## Workflow

A checked item means the slice has landed on main. It does not imply that the
larger work package or a partially supported upstream type is complete. The
roadmap ledger remains authoritative for the exact support classification and
evidence attached to every Rustler row.

D2-VM, both D2-process slices, D2-resource, and scheduler-owned custom resource
destructors are integrated. Resource monitoring/down callbacks and safe
resource-backed binaries are complete in the current R3 slice. `LOCAL_EXT` is
complete on the identity-provenance foundation, as are the terminal identity
matrix and aggregate ordering differential. The retained-resource reload race
is fixed, its focused multi-scheduler probe is stable, and the final integrated
ported-NIF run passes. Wider workspace-preflight follow-ups are core integration
work rather than unclassified Rustler surface. AOT and generated NIF-cost work
are independent programs whose status is owned by their own plans.

### Safe pause and restart checkpoint

- [x] D2-VM is integrated and is the last certified restart boundary. D1's
  worker-local arena now borrows the exact admitted VM capability.
  - [x] Authority crosses the scheduler/worker boundary as an opaque,
    single-use handoff captured by the exact VM's marked Rustler dispatch.
    Rustler source, DREAM-native source, and external consumers cannot
    construct, clone, inspect, retain, or install the real authority. The
    worker exposes only the typed atom/reference/portable-ETF operations
    needed by the active D1 arena, never an ambient current-VM accessor.
  - [x] Once an unchanged Rustler dirty body is admitted, caller death can
    discard only its completion. It cannot cancel a queued fallback body
    before start or a running body. DREAM-native dirty cancellation retains
    its existing behavior. This is a compositional proof: focused shim tests
    drop unpolled completions before queued work starts and while work is
    running, while the process-owner regression proves a fatal exit
    immediately drops its installed `pending_trap`.
  - [x] The capability scope is installed at a dispatch boundary shared by
    direct MFA calls, external-fun calls, and static or dynamic `apply`, so no
    valid marked Rustler invocation bypasses it or treats a dirty trap as
    unreachable. Same-source coverage exercises those call shapes.
  - [x] Two-VM, queued/running completion-drop, fatal pending-trap owner exit,
    nested higher-order dirty dispatch, panic/unwind, and missing-capability
    tests prove isolation and cleanup. The same-source nested proof runs
    `maps:update_with/3` with `&Native.dirty_vm_error/1`, so an atom-returning
    dirty Rustler body must retain the exact-VM handoff through the outer
    continuation. The core identity wrappers retain exact per-VM provenance;
    the separate terminal matrix supplies ADR 0040's teardown evidence rather
    than inferring it from this Rustler-specific proof.
- [x] Resume the remaining Rustler program in this order, with a review and
  green integration boundary between capability families:
  1. [x] D2-VM.
  2. [x] D2-process query operations.
  3. [x] D2-process send/effect operations.
  4. [x] D2-resource generation handoff.
  5. [x] Resource callbacks and extended ownership:
     - [x] scheduler-owned custom destructors and ordinary `Drop`;
     - [x] `down` callbacks and monitoring/demonitoring; and
     - [x] safe resource-backed binaries.
  6. [x] Close ADR 0040's remaining collection, connection-ownership, and
     terminal evidence after the wrapper foundation:
     - [x] integrate the start-only multi-scheduler owner, worker activation,
       serving, boot handoff, and quiesced final drain;
     - [x] add the narrow on-demand owner lifecycle for
       `net_kernel:stop/0`, system-only worker reset, peer node-down, and
       same-name restart; and
     - [x] complete collection parity and connection-scoped retained state
       through ADR 0040; and
     - [x] complete the remaining terminal lifecycle matrix.
  7. [x] Complete `LOCAL_EXT` and the remaining distribution stack-safety
     work. The standalone erly and DREAM decoders are already
     default-unbounded.
  8. [x] Finish realistic ports and unchanged-dependency certification.
  9. [x] Close the terminal compatibility ledger after its named identity/ETF
     prerequisites. The independent certification audits are complete:
     - [x] public-surface confinement;
     - [x] performance isolation; and
     - [x] security/trust boundaries.
- [x] Keep partial-bitstring parity as a separate checkpoint rather than an
  implicit part of a D2 restart.
  - [x] Reconstruct the checked term substrate: extracted partial bitstrings
    through OTP's 512-bit threshold copy into independent right-sized backing,
    while larger and nested results retain the original root through
    unaligned extraction, rematching, cloning, and destination copies.
  - [x] Route `binary:referenced_byte_size/1` and `erlang:split_binary/2`
    through the substrate, with canonical pinned-OTP ownership, predicate,
    binary-only rejection, and error differentials.
  - [x] Add the Rustler typed-`Binary` partial-input differential: the existing
    unchanged `checksum(Binary<'_>)` body rejects copied 511-bit and retained
    513-bit values with exact `badarg` across stock Rustler, the DREAM shim, and
    the hand-DREAM `&[u8]` twin, while the separate inspection probe keeps
    `TermType::Binary` and `is_binary == false` distinct.
- [x] Keep dormant BootImage producer/carriage cleanup as a separate deferred
  checkpoint owned by the [boot-performance plan](boot-performance.md), not as
  Rustler work. Keep AOT and generated NIF-cost work as separate checkpoints
  governed by their own plans.

### R0 — macro and differential foundation

- [x] Fix the shim's public contract, supported version, permanent boundaries,
  and same-source stock-Rustler/DREAM differential method.
- [x] Make `#[nif]` parse and validate the supported Rustler 0.37.4 options,
  normal and dirty scheduling classes, final-option precedence, export-name
  ASCII, first-position `Env`, and BEAM arity.
- [x] Route normal arguments and semantic returns through one live call arena,
  including panic conversion and `NifReturnable` outcomes.
- [x] Accept the strict `init!` grammar, including its optional first load
  callback, and loudly reject unknown assignments, malformed tails, and
  non-string modules rather than silently ignoring unsupported syntax.
- [x] Differentially cover the initial ported-NIF corpus, option diagnostics,
  macro expansion contracts, scheduling selection, and ordinary failure paths.
- [x] Implement the optional load-callback contract on the generation-aware
  transaction substrate in R2.

### R1 — safe high-level call surface

- [x] Establish the invariant `Term<'call>`/`Env<'call>` arena, stable raw-term
  handles, borrowed argument decoding, and application `Encoder`/`Decoder`
  implementations for normal calls.
- [x] Fill the ordinary scalar, tuple, list, map, binary, iodata, atom, pid,
  reference, error/return, term-inspection, and helper paths recorded as
  supported in the ledger.
- [x] Ship all eight Rustler 0.37.4 codec derives with generics, directional
  selection, exact shapes, and stable compile diagnostics.
- [x] Ship normal-call `NewBinary`, including mutation, consuming conversions,
  and zero-length behavior; retain the documented freeze-time copy caveat.
- [x] Ship normal-call double-ended `MapIterator`; preserve within-instance
  cursor laws while treating pair order as upstream-unspecified.
- [x] Ship `schedule::consume_timeslice` with checked normal-call accounting and
  dirty-call no-op semantics matching the upstream boundary.
- [x] Complete the remaining safe `Env` identity/ETF tails. Caller
  pid, local-pid validation/liveness, Latin-1 atom creation/existing lookup,
  atom text conversion, fresh reference creation, process-name lookup,
  `error_tuple`, and local-pid `send` are shipped for their documented normal,
  dirty, or initialization contexts. D2-VM also ships dirty atom creation/existing
  lookup, `make_ref`, and portable safe/trusted ETF decoding. D2-process ships
  dirty caller identity, local-pid codecs/liveness, `whereis_pid`, and the
  separately authorized send effect. D2-resource ships dirty resource
  construction, owned/borrowed decode, and return through an exact-generation
  capability. Initialization binds the process/atom/reference/send operations
  to the real load caller and supports atom-bearing Serde in its private arena.
  A destructor's no-caller environment also ships reference creation,
  portable ETF decoding, local liveness/name lookup, and local-pid send.
  Resource-down callbacks use that same bounded no-caller profile.
  VM-bound `LOCAL_EXT` now works through Rustler safe/trusted decoding.
  Resource-payload recovery now covers direct ETF, generic distribution,
  textual references, and terminal behavior. The complete same-source matrix
  remains an R4 certification row rather than an unfinished Env behavior.
  `Term::in_env` and
  `Reference::in_env` have
  Rustler's lifetime-generic signature and checked same-callback behavior.
  A distinct environment requires Rustler's handleless environment owner and
  is classified with that permanent boundary. Raw environment construction and
  C arguments are also permanent boundaries, not remaining verbs.
- [x] Ship D1 dirty semantic codecs: detach argv before scheduler handoff,
  rehydrate one worker-local arena, and immediately detach the selected result
  or exception. The unchanged-source differential covers `Term`, `Binary`,
  `Reference`, a borrowed application codec, atom-independent serde,
  fallible success/`BadArg`, raised atom-independent term payloads, and panic
  containment.
- [x] Ship D2-VM: capture an owned exact-VM capability before scheduler
  handoff and borrow it only inside D1's worker-local arena. It supplies typed
  atom admission/existing lookup and encoding, reference minting, and
  safe/trusted portable ETF decode without exposing a raw atom table, ambient
  current-VM singleton, arbitrary closure, or general host-operation handle.
  Use it to restore recursive dirty `Atom`, all semantic Rustler `Error`
  variants, atom-dependent serde/custom codecs, and `Env::make_ref`.
  - [x] Preserve Rustler run-to-completion after work is admitted. Caller death
    may discard completion but must not cancel a body still queued in the
    fallback pool. Keep this non-cancellable admission specific to unchanged
    Rustler dirty bodies; DREAM-native dirty BIF cancellation is unchanged.
    The proof composes the shim's queued/running completion-drop regressions
    with the process owner's fatal-exit `pending_trap` Drop-sentinel regression.
  - [x] Add same-source recursive Atom, five-variant Error, reference,
    safe/trusted ETF, atom-dependent serde, and nested higher-order dirty
    callback coverage; add focused two-VM atom quota/isolation and
    queued/running completion-drop and fatal owner-exit proofs.
- [x] Add read-only D2-process authority as a separate per-invocation
  capability: caller PID and VM domain plus narrow scheduler queries for
  liveness and `whereis_pid`. Never move a process `Env`, `EnvOps`, branded
  term, or `ProcessTable` borrow to the worker. Every successful enqueue wakes
  the scheduler, and both enqueue and reply closure release a waiting worker.
  - [x] Differentially cover dirty PID codecs/liveness and
    direct/dead/name/port/remote-panic lookup. Focused tests cover cross-VM
    domain rejection, admitted query-only authority, cross-home
    caller/liveness/name routing, scheduler wakeup for every synchronous query,
    and shutdown closure.
- [x] Add D2-process send/effect authority as a capability distinct from the
  query slice. Reuse the scheduler-owned exact NIF prepare/trace/commit path;
  do not widen read authority into general process effects.
  - [x] Differentially cover self, sibling, and dead-target sends. Focused
    shared-executor and dirty-effect tests cover exiting callers, target-exit
    races, trace and sequence-token ordering, waiting wakeup, multi-scheduler
    routing, shutdown, and unsupported off-slot/foreign-domain rejection before
    the message encoder.
- [x] Bind Rustler's optional initialization `Env` to the real
  `load_nif/2` caller, matching OTP's `erts_pre_nif` path rather than the
  pseudo-process environment used by destructor/down callbacks. Project only
  caller/local-pid identity, atoms, references, liveness, process-name lookup,
  exact local-pid NIF send, portable ETF, and atom-bearing Serde through one
  callback-bounded capability; expose no `EnvOps`, process table, or ambient
  VM.
  - [x] Extend the same-source load callback with caller codec/liveness,
    direct/name lookup, atom create/existing lookup, `error_tuple`, self-send,
    and atom-bearing Serde. Focused tests cover foreign-domain rejection before
    encoder side effects, and the existing load-veto/panic transaction tests
    preserve the boundary that registration rolls back while external effects
    do not.
- [x] Add D2-resource: resolve and retain the
  exact loaded-resource generation before handoff, install it through worker
  decode/body/encode/detach, and drop it only after completion. Cover dirty
  `ResourceArc` new/owned/borrowed paths, wrong-type/two-VM rejection,
  old/current generations across reload/purge/caller death, and detached magic
  payload lifetime. Custom destructor execution, process monitoring, and
  resource-binary lifecycle are shipped in R3.
  - [x] Reuse the immutable `LoadedResourceCallCapability`; do not add a
    resource registry service, worker query/reply route, `ProcessTable`,
    `EnvOps`, or public resource verb. Ordinary stateless dispatch remains on
    its unchanged path.
  - [x] Compile-check owned, borrowed, return, and aliased signatures. Focused
    worker tests prove stable magic-reference identity, wrong-type and
    two-VM rejection, exact old-generation survival after unlink/replacement,
    exactly-once final Drop, and run-to-completion after the caller discards
    its result.
  - [x] Extend the same-source stock/DREAM corpus with DirtyCpu construction,
    owned decode/return, and DirtyIo borrowed decode. R3 adds a separate
    same-source custom-destructor lifecycle result. Resource binaries are now
    covered by their own same-source result. Portable ETF weak-resource
    recovery is covered in ordinary safe/trusted, dirty CPU/I/O, destructor,
    and process-down callback contexts, with expired-byte and replacement-
    generation rejection.
- [x] Certify the safe high-level `Atom` contract for normal and dirty calls:
  codecs, exact built-ins, `Send + Sync`, one-way Term equality, truthiness,
  expression-complete `atoms!`, and exact-VM admission are shipped. Upstream
  `Copy` and raw C conversion are explicit permanent representation
  boundaries, not unfinished work.
- [x] Certify the `LocalPid` contract: local-only codecs, caller pid, liveness,
  equality/hash/order, and name lookup are shipped for normal, admitted dirty,
  and initialization calls with an opaque VM-domain token that rejects foreign
  retained values. Local-pid send is supported in all three process-bound
  environments through exact authority. Upstream `Copy` and raw C conversion
  are permanent boundaries.
- [x] Ship checked `Binary::make_subbinary` over rooted shared byte windows with
  exact overflow/bounds failure, OTP's through-64-byte copy threshold, larger
  and nested root retention (including unaligned whole-byte inputs),
  `binary:referenced_byte_size/1`, `binary:copy/1` release behavior, and
  same-source stock-Rustler/DREAM evidence. Keep the unsafe unchecked helper
  declined.
- [x] Replace value-based local-identity heuristics with ADR 0040's explicit
  Internal/External wrappers and delete the recursive distribution/BIF
  normalization walks. `LOCAL_EXT` and the terminal operation matrix are
  complete.
  - [x] Pin mutable internal-pid ordering before choosing a DREAM collection
    policy. Run one compiled escript unchanged on pinned OTP and DREAM through
    a private EPMD; cover flat-map order, lookup, exact/coercing rebuild
    equality and mutation, plus ETS `ordered_set` traversal, internal/external
    lookup, update, delete, `next`, and `prev` across activation, stop, and
    same-name restart.
    - [x] Keep the pinned-OTP 29.0.1 characterization active and deterministic:
      project runtime pids to semantic labels and raw creations to predicates.
    - [x] Replace ETS `ordered_set`'s lifecycle-mutable `BTreeMap` keys with a
      private topology-preserving AVL. Retain OTP's physical traversal and
      reusable traversal-cursor behavior across activation, stop, and restart;
      current-comparator lookup/update/delete may temporarily miss a row that
      physical traversal still reports. Pin successful and failed mutations,
      first/last/next/prev sequences, cursor reset, and AVL balance/size
      invariants without silently rebuilding.
    - [x] Complete the aggregate direct DREAM replay. The multi-scheduler
      distribution owner, lifecycle-stale flat-map physical Eq/Ord/Hash view,
      and ETS topology-preserving ordered set have focused active coverage. The
      pinned OTP compiles the source once into a BEAM-bodied escript, and the
      exact artifact then runs unchanged on OTP and DREAM with the original
      one-second Mnesia operation bounds. This keeps compiler performance out
      of the identity/Mnesia oracle while retaining byte-identical real-BEAM
      input, the 30-second outer bound, and exact aggregate report equality.
    - [x] Extend the pinned-OTP evidence to the actual arbitrary-term registry
      and Mnesia rather than inferring either from flat maps or ETS. `global`
      is the relevant registry: it retains lookup and mutation behavior in its
      unordered ETS `set`, so the fixture sorts only probe-owned semantic
      labels. A disc-less RAM Mnesia `ordered_set` retains its original
      `where_to_read` node; activation makes public reads/traversal return
      `no_exists` and leaves writes/deletes in stale-node routing until the
      operation bound, stop restores access, and restart loses it again. Keep
      that public boundary; raw access to Mnesia's named ETS table is not
      Mnesia evidence.
    - [x] Add a separate pinned-OTP 29.0.1 identity-provenance characterization
      for pid, port, reference, and local-fun creator behavior. It covers
      exact-current decode following stop/restart, stale and foreign identities,
      same-name restart, and oversized exact-current rejection with semantic
      predicates only. OTP's `NEW_FUN_EXT` encoder uses the init pid and its
      decoder validates then discards the creator, so stale/foreign creators do
      not change the decoded fun while an oversized exact-current creator still
      raises `badarg`. The focused pid/reference DREAM replay is active across
      exact-current decode, stop, stale decode, and same-name restart. The
      active aggregate replay owns a harmless `/bin/cat` port and retains it
      through stop and same-name restart, so it certifies the complete
      pid/port/reference/local-fun report unchanged on pinned OTP and DREAM.
      This does not complete the separate ordering aggregate ADR item above or
      the known-source two-VM matrix.
  - [x] Add the VM-lifetime `VmIdentityDomain` in `dreamvm-term`; evolve or
    re-export the existing `LocalPidDomain` so Rustler and core identities share
    one source-VM token rather than parallel domains. Rebase the existing
    `ReplyScope`, `LiveNodeIdentity`, and `VmScopeId` same-VM checks onto that
    token without erasing their purpose-specific wrappers.
  - [x] Give the DREAM pid, port, and reference wrappers private Internal and
    External representations while keeping `erly-symbols` canonical and
    excluding provenance from BEAM Eq/Ord/Hash. Make one coordinated API cut,
    migrate all in-repository callers, and delete ambiguous constructors rather
    than retaining deprecated aliases or requiring a version bump.
    - [x] Reconcile `Scheduler::with_node` with the non-distributed VM domain.
      Scheduler-local identities are minted as Internal wrappers from that
      domain and follow its lifecycle; construction does not fabricate
      distribution activation or reserve a public node/creation pair.
  - [x] Complete VM-domain runtime and lifecycle integration.
    - [x] Inject one domain into every scheduler/process/port table and node
      service at construction; remove allocate-then-replace assembly seams.
    - [x] Harden the current shared reference sequence so it issues
      `u64::MAX` once and then fails loudly before reuse. This closes the
      allocator-wrap prerequisite without claiming that the still-open
      collection and terminal-evidence gates have landed.
    - [x] Map that shared `u64` through OTP 29's three-word reference layout:
      low 18 bits in word zero, remaining low-32 counter bits in word one, and
      high 32 bits in word two. Timer thread ids and magic/resource markers use
      OTP's reserved word-one fields, with boundary and concurrent-nonreuse
      tests. This is numeric/wire parity; collection and terminal behavior
      remain in the unchecked evidence below.
    - [x] Keep source ownership stable while the atomically observed current
      wire name/creation follows OTP's non-distributed -> distributed ->
      stopped -> restarted -> terminal lifecycle; listener-only shutdown must
      not rebind identities while peers remain.
      - [x] Publish the complete registered node/creation snapshot atomically
        at every current static-embed, static-CLI, on-demand
        `net_kernel:start`, and dynamically named remote-client activation
        owner. Pre-existing primary and sibling handles observe that shared
        snapshot, and production exposes no name-only domain mutation. This
        substep certifies start-time publication; the following substep closes
        the on-demand stop/restart owner.
      - [x] Reset the complete wire snapshot to
        `nonode@nohost`/creation `0` after the on-demand owner has closed
        ingress, quiesced workers, reported peer node-down, and settled every
        scheduler's old-incarnation distribution work. Same-name restart
        publishes a fresh snapshot before reactivating those workers.
      - [x] Replace unrestricted snapshot mutation with typed
        non-distributed/distributed/terminal transitions. Static listeners
        commit before accept, a dynamic NameMe client adopts the exact
        irreversible handshake result before pool/routing visibility,
        and a non-forgeable non-cloneable coordinator token is the only reset
        authority for that exact incarnation. Listener-only close preserves the
        domain; re-listen rejects live peers and detached admission; a second
        coordinator cannot reset an incumbent shared domain; failed
        pre-publication binds release their reservation. All runtime-owner
        acquisitions for one domain share one last-drop group, and the last
        scheduler owner terminalizes retained projections. This does not claim
        the still-open terminal differential matrix.
    - [x] Avoid node/creation pairs retained by active or Terminal domains and
      live peer connections during activation. Static activation clamps to
      `4` and advances; dynamic NameMe reserves the immutable proposal before
      the challenge reply or rejects it. Reservations roll back on every
      pre-publication failure, and each connection retains one peer lease
      through standalone maps and the unified pool. Decoded External identities
      retain the corresponding lease in their wrappers.
  - [x] Convert every local pid, port, reference, monitor/timer/alias/request,
    magic-resource reference, and local-fun creator mint to explicit Internal
    construction.
  - [x] Keep raw ETF decode External; add explicit VM-context classification to
    direct and generic decode so source-erased exact-current node-name/creation
    values internalize and stale/foreign values remain External.
  - [x] Preserve the source domain through clone, detach, destination copy, and
    retained Rustler terms; known-source cross-VM ingress externalizes and stays
    External even on an exact visible match, never rebinding to the destination
    VM.
  - [x] Route ProcessTable, port, monitor, timer, alias, scheduler, and
    local-node operations with DREAM wrappers or domain-validated local keys
    before projecting a canonical erly identity.
    - [x] Replace pending registered-name monitor placeholder pids with one
      typed `DistMonitorTarget` carrying either a pid or `{node, name}`.
    - [x] Carry the inbound distribution peer separately from the semantic
      requester for spawn replies; a third-node requester does not identify
      the connection that delivered the request.
    - [x] Consolidate per-process `monitors_out` / `name_monitors_out` state
      behind one typed pid-or-name monitor target.
    - [x] Scope inbound registered-name monitor bindings by both peer and
      reference, matching OTP's per-connection ownership.
    - [x] Replace spawn-reply boolean/placeholder/parallel-error carriers with
      one typed accepted-or-refused outcome so retained state cannot
      contradict itself.
  - [x] Make ordinary ETF, `external_size`, iovec, Rust entry points, and
    distribution encode project from provenance; remove both recursive
    identity-rewrite walks after all entry points use the same policy.
  - [x] Preserve the representation and hot-path posture through the identity
    cut, then record the measured regression review.
    - [x] Keep the one-word `Term`, 48-byte boxed-payload guard, compact
      pid/port/reference wrappers, and same-domain key fast paths.
    - [x] Pin local pid/port/reference mint and wrapper clone at zero
      allocations, boxed term copy at its existing one allocation, and direct
      ETF encode at its fixed output-buffer allocation count.
    - [x] Cover two VMs, stale creation, oversized exact-current identities,
      fun creators, deep containers, net-kernel restart, live-creation
      collision across identity and peer/node carriers, and terminal domains.
    - [x] Run the pinned-OTP flat-map, ETS, registry, and Mnesia probes before
      choosing collection policy; do not silently repair OTP behavior under a
      parity claim.
    - [x] Run the smallest focused before/after spot review with the existing
      `live_set_contains`, `send_envelope`, and `dist_codec` rigs. The mixed
      directional result shows no broad regression signal, but concurrent host
      load and a historical erly API mismatch make it non-certifying. Keep the
      quiet-host, date-matched erly repeat as a performance follow-up rather
      than a correctness blocker; see
      [the run note](../perf/runs/rustler-identity-provenance-2026-07-28.md).
- [x] Certify the completed ordinary Atom/Term leaf as one checked slice:
  built-in atoms and truthiness; one-way Atom/Term equality; exact expression
  `atoms!` evaluation, Latin-1 bounds, retry behavior, and per-VM admission;
  Elixir struct helpers and errors; ETF encoding; VM-local/Rust/portable hash
  contracts; and the permanent raw `get_erl_type` migration.
- [x] Ship exact `Reference<'a>` and `Env::make_ref` for ordinary calls and
  initialization: the call-scoped `Copy` term wrapper, conversions, codecs,
  same-environment `in_env`, and VM-owned creation have focused coverage. The
  same-source oracle checks both ordinary and load-callback creation.
  Initialization receives the bounded real-caller/VM process capability
  described above, not a fabricated identity, ambient VM, `EnvOps`, or process
  table.
- [x] Ship exact ordinary-call `Env::whereis_pid`: direct local pids bypass
  liveness, atoms resolve only live registered processes, missing/dead names,
  registered ports, and other shapes return `None`, and Rustler's remote-pid
  unwrap panic is preserved. The same-source oracle covers the public method.
- [x] Ship exact normal-call `Env::send` and `env::SendError` through the
  local-pid-only NIF delivery seam. Dead/exiting targets and exiting senders
  report failure, sibling admission is serialized with exit, waiting targets
  wake, ordinary send tracing precedes payload publication even when the
  receiver is its own sibling-scheduler tracer, and the null-message-env
  sequence-token behavior is preserved. The same-source oracle covers live,
  self, and dead delivery.
- [x] Finish `Env::binary_to_term` and `Env::binary_to_term_trusted` beyond the
  shipped portable-ETF subset for ordinary and initialization Envs. The
  source-exact methods, same-source oracle, and focused tests now cover exact
  prefix use, trailing bytes, safe/trusted atom admission, active
  `EXPORT_EXT`, malformed and nested-compressed input, load veto/panic effects,
  and dirty decoding. The VM-local active/staged export-entry lifecycle is
  complete: declared imports survive lowering/artifacts, trusted decodes stage
  in wire order, successful flips (including `on_load` and delete) promote,
  purge never does, entries are per VM and monotonic, and visibility remains
  distinct from callability. VM-local `LOCAL_EXT` now validates through the
  exact ADR 0040 domain, and direct portable/local `NEWER_REFERENCE_EXT`
  decoding recovers a live Rustler resource through its weak association.
  Expired and foreign identities stay ordinary, encoded bytes are not owners,
  and sizing does not publish an association. Textual `ref_to_list` exposure
  and same-VM `list_to_ref` recovery use the same weak table; expired and
  foreign identities remain ordinary references, and terminal VM identity is
  rejected. Generic distribution send and same-VM return now publish and
  recover through the same table; bytes and generic trees are not owners, and
  raw, foreign, expired, stale-incarnation, and terminal cases remain
  isolated. The complete same-source differential matrix remains; no path may
  infer a payload from reference identity alone.
  - [x] Preserve complete `ImpT` through lowering and relocatable schema 3.
  - [x] Match active/staged `EXPORT_EXT` ordering and every successful
    code-index promotion seam without coupling visibility to callability.
  - [x] Add VM-local `LOCAL_EXT` support at the core ETF boundary on ADR 0040's
    completed identity-provenance wrapper foundation.
  - [x] Complete the default-unbounded ETF stack-safety program and remove
    the decoder default depth ceilings. The
    structural scanner, direct decoder mechanics, deep `Term` destruction,
    exact equality/ordering/hashing, flat sizing, structural clone/copy, direct
    encoding, safe-export walking, generic conversion, and the display-only
    DREAM-to-erly formatting bridge are iterative. The identity rewrite walks
    are gone. Cache-on/off distribution identity replay and terminal identity
    evidence remain under their explicit rows; they are not
    decoder depth ceilings.
    - [x] Replace recursive direct ETF container construction with explicit
      build frames while retaining the public legacy construction ceiling.
    - [x] Make deep `Term` destruction, exact equality/ordering/hashing, and flat
      sizing iterative, with adversarial fixture teardown.
    - [x] Make direct ETF encoding iterative while preserving canonical wire
      order, first-error precedence, and exact `NEW_FUN_EXT` size patching.
    - [x] Make structural clone/copy iterative, including shared boxed children
      and leaf fast paths, with adversarial deep-copy coverage.
    - [x] Make the safe-export walker iterative while preserving external-fun,
      environment, tuple, list, map, and record short-circuit order.
    - [x] Make the display-only DREAM-to-erly converter iterative across tuple,
      list head/tail, map, fun environment, and native-record positions while
      keeping resource and malformed-value substitution local to the leaf.
      Strict and display modes share a leaf-first engine with one active child,
      inline-small O(depth) parent continuations, direct flat-width output
      accumulation (including field-at-a-time native-record metadata), and only
      the canonical HAMT source-order allocation.
    - [x] Make public DREAM `Term` Display/Debug traversal stack-safe across
      every compound position those formatters expose. Preserve exact shallow
      output, compact formatter-mode behavior, special leaf forms, and prompt
      writer-error propagation; keep flat-width traversal state bounded and
      retain only HAMT display's required sorted pair vector.
    - [x] Remove DREAM's default BIF/NIF depth policy and private direct-decoder
      ceiling while retaining explicit caller-selected depth and size bounds.
      This direct codec already uses boundary projection rather than an
      identity-rewrite walk.
    - [x] Remove the separate erly decoder ceiling. Erly's public decode entry
      points now use one iterative frame engine with no default nesting limit.
      Focused evidence covers 50,000-level valid unary and mixed containers,
      malformed leaves, late-sibling cleanup, and atom-cache resolution on a
      128 KiB native stack. Adjacent parity checks reject nested compression,
      bound over-inflation to the declared size plus one byte, reject
      `NEW_FUN_EXT` environments above 255 entries before allocation, and
      enforce the 18-bit first-word limit only on the two legacy reference
      tags. The erly crate rustdoc and scope contract describe the same
      behavior.
- [x] Finish Rustler's feature-gated high-level `serde` module and root
  `SerdeTerm`: exact topology, conversion table, borrowed values, errors and
  wrapper panics, same-source normal-call evidence, feature absence/unification,
  checked initialization binary and atom-bearing `Result` round trips through
  the bounded load-caller atom capability, and atom-dependent dirty conversion
  through D2-VM are shipped.
- [x] Ship exact `SchedulerFlags` values, safe root/type aliases and module
  paths for the implemented surface, the empty `derive` feature spelling,
  external-facade compile coverage, and a same-source scheduler-flags oracle.
- [x] Ship standalone `thread::is_scheduler_thread` with exact normal,
  DirtyCpu, DirtyIo, module-load callback, resource-destructor, and
  unmanaged/off-slot observations.
  Keep it independent of the permanently declined worker-spawn family and do
  not infer any VM authority from the scheduler marker. Resource `down`
  callbacks are now executable and covered separately below.
- [x] Close the capability-bearing resource and callback topology
  that cannot be represented by an empty path alone: `down` callbacks,
  monitors, safe resource-backed binaries, and the other itemized
  resource APIs. Normal/dirty `ResourceArc`, `serde`,
  `types::elixir_struct`, and the standalone scheduler-thread query are shipped with their checked
  construction, conversion, and callback-context behavior. NIF-version
  spellings now resolve in
  the exact upstream chain as compatibility/minimum markers rather than C-ABI
  selectors; keep raw C-facing paths in the permanent-boundary section below.

### R2 — load and module generations

- [x] Intercept linked function-bearing `load_nif` modules by BEAM module when
  a curated basename interception does not apply.
- [x] Define pending, current, and old native module generations and their
  ownership across initial load, repeat load, replacement, delete, and purge.
- [x] Bind linked functions to the exact calling `DreamModule` generation,
  reject `apply` and same-name foreign module objects, and validate both the
  BEAM module and linked Rust owner without widening interception globally.
- [x] Preserve loaded state across commit, abort, delete, purge, legacy
  `on_load` rollback, and two independent `CodeServer` instances, with
  OTP-compatible `reload`, `upgrade`, `old_code`, and `bad_lib` results.
- [x] Stage linked functions, loaded state, and candidate resource types in one
  transaction; commit on a successful callback and roll back on `false`, panic,
  or error without publishing a partial generation.
- [x] Classify the actual calling `DreamModule`, filter collected inventory to
  its linked owner/module, and support resource-only modules plus
  `register = false` without widening interception globally.
- [x] Invoke the optional Rustler load callback in an initialization `Env` with
  exact registration-before-callback ordering and exact generation ownership.

### R3 — resource compatibility

- [x] Specify and implement a per-VM resource-type registry keyed by module
  generation and registered name, with immutable published inventory.
- [x] Route local `nif_start` process-BIF sentinels through the live process/Env
  table without changing the IR shape, pinned by a real Rustler Env-pole BEAM
  fixture.
- [x] Install the internal normal-call resource capability around the shared
  MFA funnel, local `nif_start`, and synchronous external-fun process-BIF
  re-entry. Require Rustler authoring plus exact native-owner match before any
  interception scan or lock. One nested `Option<capability>` frame must carry
  module, exact committed set, and local-node identity; `None` masks an active
  outer generation across an intervening process/static-external-fun boundary.
  Release the code-server lock before native code; this prerequisite alone does
  not expose `ResourceArc` or codecs. Benchmark its one-lock/one-frame cost with
  the public value/codec slice rather than introducing a premature cache.
- [x] Give each immutable native allocation one caller-supplied stable
  `dreamvm_term::Ref`, expose typed and erased identity borrows, and support a
  lifetime-safe erased `downcast_ref<T>(&self)`. Prove typed/erased clone and
  reconstruction identity, correct and rejected borrowed downcasts, mixed-owner
  final `Drop`, panic containment, and unchanged lease type/domain behavior
  before adding a term owner or public shim API.
- [x] Implement erased immutable Rustler resource allocations and `ResourceArc`
  identity with exact VM, module-generation, and type leases.
- [x] Prove rollback, duplicate registration, stale and cross-VM rejection,
  old-generation survival, and exactly-once destruction for the normal-call
  value/codec slice. Drive `ResourceArc` through the real `CodeServer` and
  process-BIF path across current, retained-old, delete/purge, fresh-load,
  two-VM, reload, and synchronous external-fun cases; the adjacent exact-route
  test supplies the two-module transition. Keep same-domain re-encoding
  distinct from exact-generation decoding. Keep a stock/shim
  oracle for a BEAM resource term retained across delete/purge/fresh load,
  without exercising Rustler's unsupported CREATE-only hot-upgrade boundary.
- [x] Add ordinary resource argument/return codecs, borrowed `&T` decode,
  `Term::try_get_resource`, type naming, and registration-order selection.
- [x] Carry exact loaded-resource authority into marked dirty Rustler workers
  for construction, owned/borrowed decode, return encoding, and detached
  completion. Preserve old-generation and caller-death lifetime without
  exposing scheduler state or widening ordinary dispatch.
- [x] Keep Rustler last-term destruction distinct from DREAM's force-close and
  tombstone lifecycle; neither contract may be approximated by the other.
- [x] Source-verify that Rustler's `ResourceArc::new` reaches
  `enif_alloc_resource` and that ERTS has an internal checked-build assertion
  calling it "not allowed in load/upgrade", with no defined supported result.
  Treat this as a rejected boundary rather than a provisional-generation
  feature: mask any ambient normal-call capability, contain the constructor
  panic, record a sticky violation so user `catch_unwind` cannot bypass DREAM's
  load veto, and prove that the payload drops exactly once and rejected state
  remains unpublished. Prove that the sticky shim scope clears with a later
  independent registration; retain the same-VM abort/retry proof in
  `aborted_resource_registration_does_not_leak_a_searchable_type`. Use source
  anchors plus the focused DREAM test; do not execute assertion-protected
  upstream behavior as a stock oracle.
- [x] Add scheduler-owned finalization for `#[resource_impl]` custom
  destructors and ordinary Rust `Drop`, with a fresh no-caller callback Env,
  exact-generation allocation gating, bounded per-VM admission/drain, panic
  containment, and shutdown fallback.
  - [x] Differentially prove the unchanged custom destructor on stock Rustler
    and DREAM: scheduler context, reference creation, portable ETF, local
    liveness/name lookup, and no-sender local delivery.
- [x] Add the `#[resource_impl]` process-`down` callback profile after defining
  its monitor lifecycle.
- [x] Add independent process monitoring and demonitoring for resources with
  exact callback context and panic handling. Each call mints a globally unique,
  opaque, copyable monitor token; the registry binds it to the exact allocation
  and the runtime's canonical `VmIdentityDomain` rather than minting a parallel
  VM identity. Exit claims a strong borrowed callback job before final
  destruction, while demonitor, resource destruction, or shutdown silently
  cancel work they claim first. The shared per-VM auxiliary bound is reserved
  before a monitor becomes observable.
  Focused tests cover dead and foreign targets, multiple same-target tokens,
  exact callback pid/token, repeated and cross-resource/VM demonitoring,
  resource destruction, purge and stopping, callback panic, final-owner
  ordering, concurrent demonitor/exit/final release, and sibling-scheduler
  process exit.
- [x] Add safe resource-backed binary aliasing with a closed allocation
  manifest and named binary lease that outlive every retained binary view.
  Strengthen the selector to a higher-ranked borrow, accept retained binaries
  in exact resource decoders, preserve the 512-bit copied-view boundary, cover
  normal/dirty/init authority, send, generation replacement, panic, copy/ETF
  identity loss, and final ownership in focused and same-source tests, and keep
  the unchecked helper absent.

### R4 — certification and ports

- [x] Expand the same-source corpus across feature-gated codecs, dirty paths,
  generation transitions, and the realistic stateful-resource composition.
- [x] Extend the evidence corpus across ADR 0040's terminal ledger rows.
  Stock Rustler cannot retain values beyond VM teardown, so the terminal
  operation matrix is a focused DREAM proof rather than a same-source oracle.
  - [x] Differentially certify the BEAM-visible `LOCAL_EXT` contract with one
    unchanged pinned-OTP/DREAM probe: nested internal pid/port/reference
    same-runtime round-trip, outer compression, corrupt wrapper-hash
    rejection, and both `local`/`deterministic` option orders. Keep byte
    equality out of the oracle because the hash is intentionally
    runtime-local.
  - [x] Complete the weak resource-reference ETF rows that one stock one-VM
    process can express. The unchanged source covers ordinary safe/trusted,
    dirty CPU/I/O, destructor, and process-down callback recovery, expired
    bytes, and exact replacement-generation rejection.
  - [x] Complete the remaining terminal lifecycle rows. The active matrix
    covers distributed and non-distributed teardown across retained
    pid/port/reference values, every mint and exact-current classification
    family, direct and generic ETF, lifecycle mutation, and cross-VM transfer.
- [x] Add one realistic stateful resource port to the same-source corpus. The
  watched-buffer flow composes synchronized mutation, retained resource-binary
  ownership and decode, monitor/down delivery, successful and repeated
  demonitoring, and scheduler-owned final destruction. Compare the exact
  application outcome on stock Rustler and the unchanged DREAM shim; do not
  force the hand-DREAM port to imitate Rustler's last-owner lifecycle.
- [x] Prove a nontrivial unchanged dependency graph through the supported
  assembly workflow. Dedicated same-source fixtures separately cover
  derive-heavy, dirty, and stateful resource behavior without requiring one
  ecosystem crate to combine every compatibility family.
  - [x] Compile and run `rustler_logger` 0.4.3 unchanged as the first bounded
    dependency proof. Exercise its `#[log_to_elixir]` proc-macro wrapper,
    scoped `Env`, Atom/map metadata, `whereis_pid`/liveness/send chain, and
    normalize the log tuple observed by Elixir across stock Rustler and DREAM.
    Do not call its process-global panic-hook initializer in this first proof.
- [x] Publish the schema-v1 assembly compatibility report with deterministic
  executable/build provenance, linked modules/NIFs/resources, a coarse
  supported/caveated/permanent-decline ledger, and explicit coverage gaps. Its
  `ledger_scope` states that static inventory is not terminal conformance
  certification.
- [x] Stabilize retained-resource delete/purge/reload before calling the
  unchanged ported-NIF program certified.
  - [x] Isolate the failure from dirty scheduling. The minimal sequence retains
    a normal `ResourceArc`, deletes and purges its wrapper module, then calls
    `code:load_file/1`. In 20 fresh multi-scheduler runs from the assembled
    ported-NIF executable, reload returned
    `{module, 'Elixir.PortedNif.Native'}` 7 times and
    `{error, on_load_failure}` 13 times.
  - [x] Locate the unstable boundary. The explicit code operation prepares and
    stages the replacement, and its pinned `@on_load` runner reaches the direct
    `erlang:load_nif/2` intercept. The unchanged callback then vetoed the load
    only when `whereis_pid(application_controller)` returned `None`.
    Initialization name lookup read the VM-global registry but incorrectly
    required the registered pid to reside in the load runner's scheduler-local
    process table. Resource registration, preflight, and finalization remained
    stable.
  - [x] Add a deterministic sibling-scheduler regression and resolve a
    registered pid by VM provenance rather than caller-scheduler residency.
    A newly assembled artifact containing the fix completed 50 of 50 fresh
    retained-resource delete/purge/reload runs successfully under normal
    multi-scheduler execution; the historical pre-fix samples completed only
    7 of 20 and 28 of 50. Exact-generation resource identity and admitted
    dirty run-to-completion remain unchanged.
- [x] Remove every remaining `partial / design-gated` implementation row by
  supporting it or moving it to a source-verified permanent boundary.
  The certification rows below are checked; no unclassified runtime behavior
  remains.

## Upstream: Rustler 0.38.0 is out and is the OTP 29 release

Released 2026-05-25, found by the ecosystem tier rather than by watching
upstream: `rustler_tests` fails to build against the pinned OTP on **both**
engines with `the package 'rustler_test' does not contain this feature:
nif_version_2_18`. OTP 29 raised the NIF version to 2.18 and 0.37.4 knows up to
2.17, so the shim's certified version is now behind the toolchain DREAM pins.

Not a version bump. From upstream's changelog, 0.38.0:

- adds `Term::size` gated on `nif_version_2_18` (#731) — a new API the shim
  would have to provide;
- takes direct UTF-8 atom support on `nif_version_2_17` and **introduces new
  atom-creation signatures, deprecating the old ones** (#732);
- **removes deprecated codegen features** (#701), which is breaking.

So this is a certified-surface decision that belongs to this plan, not an
incidental edit: `0.37.4` appears in roughly ten places including
`rustler_compatibility.rs`'s ledger authority, the shim's own crate version,
`xtask`, and four scope or design documents.

Two consequences worth stating:

- Bumping the shim moves the ecosystem corpus automatically, because
  `ecosystem-matrix.toml` anchors Rustler's tag to the shim's `package.version`
  through `rustler-{version}`. That anchor exists precisely so this pin cannot
  drift from the shim it mirrors.
- Until then the symmetric failure is correctly attributed and costs nothing:
  it is recorded once in the manifest's `observed` field, with no DREAM
  investigation opened.

- [ ] Decide whether to track 0.38.0, and if so sequence the atom-signature
  change, `Term::size`, and the codegen-feature removal against the existing
  certified rows.

## Permanent boundaries

Completion does not mean reproducing Rustler's C/ERTS implementation model.
The following remain permanently declined:

- the general C `erl_nif` ABI, `NIF_TERM`/`NIF_ENV`, `ErlNif*`, `enif_*`, the
  public `sys`, `wrapper`, and C-facing `codegen_runtime` machinery, dynamic
  `.so` loading, and dynamic C resource calls;
- the ERTS allocator surface and constructing raw NIF entries directly;
- exact handleless `OwnedEnv`, process-independent environments, `SavedTerm`
  coupled to that model, arbitrary-thread handleless `enif_send`, and the
  Rustler worker APIs and distinct-owner `in_env` copy branch built on it; use
  explicit VM/process handles and detached terms instead;
- retrofitting DREAM cancellation points into an unmodified dirty Rustler NIF
  body; compatibility bodies retain Rustler's run-to-completion behavior; and
- a general-purpose C compatibility shim. A future curated C shim requires a
  concrete consumer and a new ADR exception.

Raw or unchecked constructors that would bypass DREAM's safe call arena or the
unsafe-code policy remain declined even when the corresponding safe high-level
behavior is supported.

## Completion gates

- [x] The roadmap ledger contains only supported rows, documented representation
  caveats where upstream leaves behavior unspecified, and permanent declines.
- [x] Every supported semantic row has a stock-Rustler/DREAM same-source oracle
  or another explicitly justified differential proof. Terminal teardown uses
  the focused DREAM matrix because stock Rustler cannot retain values beyond
  VM teardown; aggregate identity ordering and retained-resource reload are
  active and stable.
- [x] Load and resource tests cover two independent VMs, generation transitions,
  load-callback order and rollback, duplicate and `register = false` behavior,
  resource-only modules, stale and cross-VM handles, and exactly-once drop.
- [x] Assembly proves a nontrivial unchanged Rustler dependency graph, not only a
  hand-written shim smoke test.
- [x] The public native-extension and assembly guides describe the supported path,
  caveats, and migration diagnostics for both Rust-first and BEAM-first users.
- [x] Add `docs/guides/rustler-vs-native.md` with a one-minute choice and the
  same small function implemented both ways. Compare portability, codecs,
  resources, environments, scheduling, async work, reductions, hot-code
  behavior, multi-VM use, performance, and trust; distinguish shared substrate
  from adapter-only APIs; call out common wrong turns and migration paths; and
  link checked examples. Link the guide from the guides index and the detailed
  native-functions guide when it lands.
- [x] A final surface audit classifies every Rustler-motivated API: compatibility
  shapes are reachable only through the Rustler facade, DREAM-native users have
  one canonical safe path, low-level hooks and capability constructors are
  private or narrowly scoped, and duplicate adapters are consolidated.
  Compile-fail and dependency checks prevent non-Rustler consumers from
  reaching adapter internals.
  - [x] Label the current cross-crate compatibility seams in rustdoc, hide
    plumbing from ordinary generated documentation, and name the canonical
    DREAM-native alternative. Keep shared improvements such as iterative ETF,
    ordinary resource ownership, and canonical BIF scheduling unmarked.
    Generated Rustler code still requires public cross-crate hooks; those
    names remain a documented generated ABI and receive no runtime authority
    without a DREAM-created dispatch call.
  - [x] Compare the high-level facade item-by-item with locked Rustler and
    Rustler Codegen 0.37.4. Remove non-upstream Atom/OwnedBinary conveniences
    and raw-term equality, keep `atoms!` construction in the doc-hidden
    generated ABI, and compile-reject the declined C-entry and NIF-2.16 dynamic
    resource-call families. Distinct-Env tuple construction remains named with
    the ADR 0040 provenance work rather than flattened into the supported row.
- [x] A final performance-isolation audit compares a pure-BEAM control, empty
  DREAM-native and Rustler-compatible calls, representative argument/result
  promotion, resource access, module load/reload, and NIF ETF decode.
  Compatibility costs remain confined to compatibility paths, and every
  intentional delta is documented.
  - [x] Trace the pinned OTP 29.0.1 and Rustler/Codegen 0.37.4 normal and dirty
    dispatch, conversion, and `consume_timeslice` contracts against DREAM's
    live process accounting and bounded worker ownership.
  - [x] Record the pure-BEAM, empty native, empty compatible, promotion,
    resource-generation, load/reload, and iterative ETF paths without
    combining unrelated component benchmarks into a fabricated speed ratio.
  - [x] Publish the user-facing cost model and retain exact focused checks,
    component instruments, quiet-host application method, and measured
    optimization triggers in the maintainer performance audit.
- [x] A final security-surface audit keeps activation fail-closed on exact
  owner, VM, and generation; keeps capability constructors and private hooks
  outside supported application facades and narrow within the generated/runtime
  ABI; documents callback authority; and confirms raw/C, dynamic, and
  handleless-thread escape hatches remain absent. Public docs state native code
  is trusted in-process host code rather than a sandbox.
  - [x] Gate local wrapper interception, shared MFA dispatch, and synchronous
    external-fun re-entry before decode or body execution. Static normal,
    dirty, and process-aware registrations all require the declaring native
    crate's exact module load to have committed; an unactivated, vetoed, or
    replacement generation raises OTP-shaped `nif_not_loaded`.
  - [x] Keep activation and loaded-resource authority scoped to the exact code
    server and generation. True local interception retains exact current-or-old
    authority; fully-qualified MFAs and named external funs follow OTP by
    selecting committed current code. One short registry transaction returns
    the owned snapshot used for both admission and body authority, so a reload
    cannot skew those stages. A same-named module in another VM cannot borrow
    the outer VM's thread-local capability during synchronous nested re-entry,
    while an activated inner VM selects its own current resource set.
  - [x] Audit ordinary, dirty, initialization, destructor, and down-callback
    capability projections; atom/export admission; resource ownership; and
    panic/unwind containment. Compile-fail surface checks keep raw C modules,
    dynamic resource calls, handleless environments, worker spawners, and
    private runtime crates outside supported Rustler source.
  - [x] Reconcile rustdoc, public Rustler guidance, crate scopes, the trust
    model, and this ledger without claiming native Rust is a hostile-tenant or
    process-isolation boundary.
- [x] The workspace gate and the dedicated ported-NIF check pass for the final
  integrated program.
  - [x] The security/trust cut passes its full `just gate`, unchanged-source
    ported-NIF oracle, compatibility-report tests, and external-consumer check.
  - [x] Repeat the final integrated-program gate after retained-resource
    reload is stable. The integrated `just gate` and a fresh `just ported-nif`
    both pass; the latter rebuilds and compares the hand-DREAM and unchanged
    Rustler-shim assemblies.
