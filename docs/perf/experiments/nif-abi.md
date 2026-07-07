# NIF native-call ABI -- the "native code" half of v0.7

> **A CAPABILITY lever, not a latency-rig lever.** Unlike every other entry
> here, this moves no ratio toward parity -- it converts honest-`notsup`
> surfaces into real functionality. Measure by "real zstd/crypto works +
> byte-matches OTP," not by a DREAM/C-BEAM ratio.

- **Lever**: a native-call ABI so DREAM runs code whose only OTP implementation
  is a NIF (zstd, exotic-curve/PQC crypto, user NIFs; esock is consumer-gated,
  see below), and the shared foundation for v0.8 Erlang<->Rust interop.
- **Branch**: `perf/nif-abi`
- **Status**: ACTIVE (2026-07-03). The design fork is resolved -- ADR 0025
  (NIF-0, accepted) adopts the Rust-native boundary as the spine. The design program
  behind this track was worked out in full archive-side (Daniel, 2026-07-02)
  and is being lifted inline into the workspace as each chunk starts; this doc
  and the ADR carry everything the track needs (the workspace stays
  self-contained).

## Current state

DREAM has **no NIF runtime**. `erlang:load_nif/2` is intercepted and returns a
BEAM-faithful `{error,{load,not_supported}}`
(`dreamvm-interp/src/dispatch/runtime_code_loading.rs`); three basenames
(`crypto`, `bcrypt_nif`, `argon2_nif`) fake-`ok` (and `prim_tty` gets a
distinct `{error,{reload,prim_tty}}` arm) so the wrapping modules' `-on_load`
hooks commit and DREAM's **native Rust BIF kernels** answer at MFA dispatch
instead of loading the C NIF. Honest-`notsup` surface: zstd,
exotic-curve/PQC crypto, `socket`/`prim_socket` (esock -- degrades exactly like
an esock-disabled OTP build; see backlog `## Network / TLS`). The seams to
extend (NOT reinvent): `RustProcess` (`dreamvm-rust-process` -- native-process
boundary), `Resource<T>` (`dreamvm-resources` -- the `enif_make_resource`
analog + GC drop hook), the trap/resume model (`NativeOutcome::Trap(future)` (was `BifReturn::Trap`) +
`pending_trap` + per-slot noop-waker polling -- the dirty-scheduler home,
already in production use via `dreamvm-bif-file`'s
`trap_io(spawn_blocking(..))`).

## THE DESIGN FORK -- RESOLVED (NIF-0 ADR)

`ERL_NIF_TERM` **IS** a C BEAM `Eterm` machine word; parts of the `enif_*` API
bit-inspect it with no env. DREAM's narrow tagged-u64 `Term` (ADR 0013) shares
none of that layout (different tags, i61 vs i60 smallints, Rust-heap pointers,
atom/pid/port/ref boxed not immediate), so binary `erl_nif` compat would need a
per-call Eterm-emulation arena + marshaling shims at every `enif_*` boundary --
large, unsafe, coupled to ADR 0013 internals exactly while the perf program
wants freedom to move them.

**Decision (ADR 0025, accepted 2026-07-03):**

- **(B) the DREAM-native Rust boundary is the spine.** One call context
  (`Env`), one outcome protocol (return / exception / trap / await-reserved),
  typed conversion (`FromTerm`/`IntoTerm` + derives), `Resource<T>` for opaque
  state, native processes for stateful services. Every shipped mechanism
  (`#[bif]`, `Resource<T>`, `RustProcess`, the async-BIF bridges, MFA
  interception) is already (B)-shaped.
- **(A) general C `erl_nif` binary compatibility is permanently out of
  scope** -- not deferred. "NIF support" means the Erlang-visible contract of a
  NIF-backed package (module/function/arity/semantics) is satisfied by
  compiled-in Rust, differentially verified per ADR 0008. The `.so` never
  loads.
- **(C) a narrow curated shim is parked behind a trigger** (a concrete
  consumer whose NIF demonstrably cannot be re-authored at acceptable cost),
  as its own future ADR under the ADR 0021 necessary-FFI carve-out.
- **NIF-package interception is promoted to registry data**
  (`NifPackageRegistration`: package, `.so` basenames, MFA->kernel table,
  verified-against version range; collision = boot error) replacing the
  hand-wired `try_intercept_*` special cases.
- **Dispatch precedence is baked at table-construction time, never checked
  per call** -- native-BIF-wins and Tier-0 routing resolve when dispatch
  tables are built; collisions are boot/load-time errors. (The v0.5
  BIF-shadowing bug was a per-call precedence failure; this makes the class
  unrepresentable.)
- **rustler compatibility = migration guide, not an API shim** (rustler's API
  assumes C-BEAM env semantics this boundary deliberately does not
  reproduce).

## Sub-chunks (resequenced 2026-07-03)

Pre-track correctness (not NIF chunks, land first):

- **P1+P2 native panic fixes (S)**: a `RustProcess::handle_message` panic
  unwinds into the scheduler and kills the VM (catch at the drive -> exit
  `{rust_panic, Msg}`); panicking tokio host tasks die silently (own the
  JoinHandles, handle `is_panic`). Present-day production hazards; NIF-1
  builds on the same seams. (The rest of the P-family: P3 poisoned-resource =
  dead-resource and P7 drop-catch land with NIF-3; P4 truncated-message
  reasons with the process tier; P6 stop crash-dumping *caught* BIF panics --
  see backlog `## Other resilience`.)

The track:

- **NIF-0 (S)** DONE 2026-07-03: ADR 0025 adopted; factual claims verified
  against source (the `("load_nif", 2)` interception arms in
  `runtime_code_loading.rs`, the ADR 0013 Eterm impedance).
- **NIF-1 -- CHECKPOINT 1 MERGED (2026-07-03)**: the wake consolidation
  (every wake path through `Process::wake_eligible()` + the reserved
  `trap_wants_mailbox` bit; per-arrival-kind conformance test;
  ApplyFunWaiting confirmed not-needed -- never assigned today) and the
  Env facade (layer-5 `Env<'e,'a,Proc>`, privileged verbs as defaulted
  `BifProcess` methods implemented in interp; DORMANT until the
  NativeOutcome entry consumes it; `spawn` deliberately deferred to the
  NativeProcess tier).
- **NIF-1 -- CHECKPOINT 2 (deliverable B) DONE 2026-07-03**: the
  `NativeOutcome` outcome protocol. `BifReturn` -> `NativeOutcome`; the outer
  `Result` folded into the enum (`Except` variant); `Trap` non-Clone by
  construction (the panicking Clone landmine deleted); `AwaitMailbox`
  reserved as an uninhabited empty-enum payload (named+documented,
  unconstructible); `ApplyFunCall` kept as a `#[doc(hidden)]` internal HO-BIF
  resume variant the macro is structurally unable to emit. The brief's "~6
  match sites" estimate was ~15x low: **~28 functions / ~100 arms** in
  `dreamvm-interp` moved (op_bif0..3, op_gc_bif1..3, dispatch_resolved_mfa,
  op_nif_start_bif_intercept, finish_ho_bif_step, apply_fun_inner,
  handle_sentinel_with_pending_apply_fun, the 7 `try_intercept_*`, delegate,
  dispatch_erl_prim_loader/file_consult/runtime_bif, splice_autoloaded_module,
  prepare_apply2_dispatch, drain_pending_pdict_writes,
  deliver_ets_give_away_transfer, setup_closure_entry, `Apply2Setup::BifResult`)
  plus the JIT `shim_bif1/2` and the sched spawn-target exit-reason path. The
  unified bif-erlang `BifTable`/`ProcessBifTable::dispatch` return bare
  `NativeOutcome` (production interp/JIT); the test-only per-crate
  `BifTable::dispatch` methods wrap it back to `Result<NativeOutcome, Exception>`.
  The fast pool wrapper (`bif_X_bif`) keeps today's codegen byte-identical for
  pure BIFs and is not emitted for trapping/HO BIFs (killing the panic arms).
  Gates: build+clippy clean, unsafe-jit equivalence 48/48, full
  `cargo test --workspace` green.
  **B1 measured, not just argued** (whole-binary interleaved A/B,
  interp-only builds, old=pre-fold main vs new, N=11-15/workload): fib(32)
  median **-3.3%**, sieve(50k) **-1.3%** -- the op_bif/op_gc_bif arms that
  changed are FASTER (each dispatch match collapsed 2-level
  Result+BifReturn -> 1-level NativeOutcome). pingpong 400K read
  +0.3% min / ~+1.0% median across 3 passes on a not-fully-quiet box
  (min<->median gaps 1.3-2.0%, one 6-min transient); the one changed path it
  exercises (`self/0` via ProcessBifTable dispatch) was DISASSEMBLY-VERIFIED
  strictly simpler (lost a match level; `AwaitMailbox` is uninhabited = no
  arm; `Except` is the cold raise arm), so the residual median delta is
  whole-binary layout jitter (the documented pingpong ~1% band), not B logic.
  Verdict method: mechanism ruled out by code comparison, not by re-running
  the bench until it agreed.
- **NIF-1 REMAINING (follow-on lanes off deliverable B)**:
  - **C registration unification**: fold the hand-wired `PROCESS_BIF_REGISTRY`
    into the inventory path with boot-time collision errors; make the dispatch
    tables runtime-insertable (RwLock / CoW-Arc, chosen by measuring the
    dispatch bench neutral). Surface: `PROCESS_BIF_REGISTRY` in
    `dreamvm-bif-erlang` (dispatch/lib/process/term_to_binary/time_calendar/
    erts_internal), `dreamvm-bif-ssl` (lib/tls), `dreamvm-sched/environment`,
    `dreamvm-interp`, `dreamvm/lib`. The macro currently SUPPRESSES
    `inventory::submit!` for `wants_process` BIFs.
  - **D precedence-at-table-build**: resolve native-BIF-wins + interception
    routing ONCE when tables are built; no dispatch site consults precedence
    per call; collisions become boot/load-time errors (ADR 0025 decision 5;
    makes the v0.5 BIF-shadowing bug class unrepresentable). Surface:
    `op_nif_start_bif_intercept` + the 7 `try_intercept_*` in `dreamvm-interp`.
    Gate = the dispatch micro-bench neutral-or-better after removing per-call
    checks.

### NIF-1 C+D checkpoint (2026-07-03) -- decisions + the D finding

> **C LANDED 2026-07-03 (`feat(nif1): unify process-BIF registry onto the
> inventory path`, merged 39f4f357).** The recipe below was executed exactly.
> Real surface was 118 bif-erlang entries (112 macro + 6 hand shims: exit/2,
> exit_signal/{2,3}, alias/{0,1}, unalias/1) + 1 bif-ssl + 7 consumers -- the
> "57 + 3" estimate ran ~2x low, caught by enumerate-first. The static array
> is now a `LazyLock<Vec>` collected from `inventory::iter`; `ProcessBifTable::
> new` -> `from_registrations` panics on duplicate MFA naming both origins
> (constructed-input `#[should_panic]` test). Transitional audit reconstructed
> the 118 entries EXACTLY (0 cost/MFA divergences) before deletion. Gates:
> workspace 639/0, gate, conformance 11/11, `just acceptance` 23/23. Net -972
> lines. **NIF-1 is now complete.** (D needed no code, as found below.)

Investigation of the C+D surfaces resolved both design questions and found
D is already satisfied. The surface maps above understated both surfaces the
same way the deliverable-B "~6 match sites" estimate did (real: ~28); the
corrected numbers and decisions:

**D (precedence-at-table-build) -- ALREADY SATISFIED; no code change.**
The invariant ADR 0025 decision 5 demands (no dispatch site decides
native-vs-bytecode PRECEDENCE per call) already holds:

- `op_nif_start_bif_intercept` does not consult precedence per call. The
  `NifStartBifIntercept { bif, arity }` opcode carries a `BifRef` that
  `dreamvm-ir/src/lower.rs` (~L185) resolves ONCE at module load via
  `bif_resolver.resolve_bif(...)`. The dispatch site just runs the pre-baked
  ref. This is the exemplar of the pattern decision 5 wants.
- The `try_intercept_*` chain is NOT 7 functions; it is 26 intercepts + 2
  BIF-arm guards (`is_maps_iterator_fun_order`, `unicode_bif_defers_to_bytecode`),
  classified A=pure-MFA 9 / B=MFA+runtime-state 11 / C=MFA+arg-value 8. NONE
  makes a per-call native-vs-bytecode precedence decision of the decision-5
  kind. The native-wins-for-registered-MFA precedence is already baked as
  data: fixed module sets (`PASSWORD_NIF_MODULES`, `OS_MON_MODULES`), the
  static `bif_table.lookup`, and the fixed chain ORDER -- none consults a
  loaded-module rule per call.
- The five arms that DO branch native-vs-bytecode
  (`unicode_bif_defers_to_bytecode` defers `/3` to `unicode.beam`;
  `try_intercept_unicode_encoding_trap` redirects `/2` to `*_int/2`;
  `is_maps_iterator_fun_order` suppresses the native `maps:iterator/2`;
  `try_intercept_file` pread/pwrite fd-shape split;
  `try_intercept_application_controller` falls through to `.beam` until
  `ac_tab` exists) are each gated on a runtime ARG VALUE (encoding term,
  Order fun, fd shape) or ambient STATE (`ac_tab` created), never on the MFA
  triple. These are the "genuinely dynamic -- STOP and report" arms: the SAME
  MFA legitimately goes native or bytecode by value/state, so forcing them
  into an MFA-keyed table would reintroduce shadowing, not remove it. They
  must stay per-call routing. The v0.5 BIF-shadowing precedence-failure class
  is already unrepresentable in this chain.

Constructive follow-on (optional, small): make the ordering/data-baked
precedence EXPLICIT so a later reader does not "optimize" the C-class arms
into an MFA table and reintroduce the bug -- a doc/comment note at the chain
head, not a dispatch change. No micro-bench gate applies (nothing per-call
was removed).

2026-07-07 scoped call_ext dispatch follow-on: the dynamic arms above still
block a broad MFA-table rewrite. The safe local change is narrower:
direct `CallExt` and `CallExtOnly` sites now distinguish an IR-cached static
BIF miss from a dynamic apply/call_fun lookup, so a direct cached miss no
longer probes the static BIF table again. Dynamic apply paths still run the
same intercept order and still resolve the BIF table at runtime. The
`BifTable` and `ProcessBifTable` MFA indexes now store the registry's static
borrowed names, so table lookups no longer allocate owned `String` keys.
Process-BIF index caching on `ExtFunc` remains a wider IR change, and the
try_intercept chain remains per-call because of the dynamic exceptions listed
above.

**C (registration unification) -- decisions made; conversion is its own
validated chunk.** Two design questions resolved:

- *RwLock vs CoW-Arc for runtime-insertable tables: CoW-Arc at SNAPSHOT
  granularity (arc-swap-style), never per-lookup locking.* Measured
  (dependency-free read-path microbench, 130-entry `(String,String,u32)`
  keyed map, 50M lookups x3 passes, quiet box): baseline bare-`HashMap::get`
  ~27.6 ns/lookup; per-lookup `RwLock<HashMap>` read-guard ~32.8 ns (+19%);
  per-lookup `RwLock<Arc<HashMap>>.read().clone()` ~39.8 ns (+44%). The
  tables today are ALREADY an immutable, lock-free `Arc<BifDispatch>` shared
  across schedulers with no lock (`dreamvm-sched/environment.rs` L173/L188),
  so the read path pays ZERO synchronization now. Per-lookup RwLock or
  Arc-clone both REGRESS it; the only read-neutral way to admit runtime
  insertions is to keep the per-lookup read a bare snapshot `get` and move
  synchronization to a coarse WHOLE-SNAPSHOT swap at module-load (readers
  finish on the old snapshot; the next slot picks up the new Arc). That is
  CoW-Arc at table granularity -- the read path is unchanged, so the "dispatch
  bench neutral" gate is met by construction (the hot read is untouched). Do
  NOT add a per-lookup lock.
- *Collision = loud boot error naming both origins.* The unified inventory
  path enables real origin naming: each `ProcessBifRegistration` carries an
  origin (`module_path!()` / `Location`), and table construction fails boot
  loudly when two registrations claim one MFA, printing both origins (the
  current `ProcessBifTable::insert` panics `duplicate ... {m}:{f}/{a}` but
  names no origin -- last-writer-adjacent only because the static array order
  is fixed). Constructed-input test: a deliberately-colliding registration
  fails construction with both origins in the message.

Corrected C surface (the brief's "bif-erlang x5 + bif-ssl x2" was a doc
reference count, not the entry count): `PROCESS_BIF_REGISTRY` in
`dreamvm-bif-erlang/process.rs` holds **57 entries**, of which **54 are
macro-generated `bif_*_shim`** (auto-submittable once the macro emits for
`wants_process`) and **3 are hand-written** (`shim_exit_2`,
`shim_exit_signal_2`, `shim_exit_signal_3` -- need explicit submits carrying
their array cost). `dreamvm-bif-ssl/tls.rs` holds **1 hand-written**
(`shim_controlling_process_2`; its inner `_proc_inner` is NOT `#[bif]`).
`dreamvm-sched/environment.rs` does `ProcessBifTable::new()` + one
`extend_from` (ssl). An acceptance test reads the array directly
(`dreamvm-acceptance/tests/multi_peer_remote_monitor.rs` L85/795) and must
migrate to a table lookup. `dreamvm-interp` and `dreamvm/lib` are consumers,
not registries.

Home for the shared inventory type: `dreamvm-process` -- it owns
`ProcessTable`, both `dreamvm-bif-erlang` and `dreamvm-bif-ssl` depend on it
(bif-ssl cannot depend on bif-erlang, which is why bif-ssl clones the
`ProcessBifEntry`/`ProcessBifFn` types today), and it already depends on
`dreamvm-error` (`NativeOutcome`) + `dreamvm-term` (`Pid`/`Term`). It does
NOT yet depend on `inventory` (add it). `dreamvm-error` cannot host it
(`ProcessBifFn` names `ProcessTable`, above the error tier).

Self-validating conversion recipe (de-risks the mechanical step): (1) add
`ProcessBifRegistration` + `inventory::collect!` in `dreamvm-process`,
`ProcessBifFn` canonical there; (2) macro emits
`inventory::submit!{ ::dreamvm_process::ProcessBifRegistration { .. cost:
<static-cost-token> .. } }` for `wants_process` (drop the suppression); (3)
add a TRANSITIONAL test asserting the inventory-collected set == the current
`PROCESS_BIF_REGISTRY` set by (MFA, cost) -- this AUTO-AUDITS all 54 entries
for cost/MFA-key divergence (the one silent hazard: an array entry registered
under a different MFA/cost than its `#[bif]` attribute); (4) only after that
test is green, delete the array + the 3 hand-shims get explicit submits +
migrate the acceptance test; (5) ssl submits its 1 shim, delete its parallel
`ProcessBifEntry`/registry; (6) `ProcessBifTable::new` collects from
`inventory::iter` with the loud two-origin collision; drop `extend_from` +
the `environment.rs` call. Gate: `just gate` + full `cargo test --workspace`
+ unsafe-jit equivalence + `just acceptance` on a clean env (this touches the
spawn/monitor/link/send dispatch spine -- per-crate green is necessary, not
sufficient; the N=CPU-flip regression is the precedent). Because it changes
the dispatch spine and needs the acceptance suite to converge, it lands as
its own validated chunk, not bundled with an unrelated change.
- **NIF-1 (M/L)** the boundary: `Env<'a>` facade (verbs-not-handles over the
  existing `BifProcess::Ctx` GAT; ambient term construction -- no `heap()`
  method; two-tier facade over the `ProcessImpl` / `ProcessBifCtx` disjoint
  borrows) + `NativeOutcome` (one semantic protocol, TWO entries: the fast
  bare-`Term` entry preserves today's pool-wrapper codegen exactly; the full
  entry carries Return/Except/Trap) + inventory registrations all the way down
  (runtime-insertable tables -- RwLock/CoW-Arc, not frozen statics).
  **Also owed by NIF-1**: name (not implement) the `AwaitMailbox` variant so
  `NativeOutcome` never takes a breaking change; consolidate the scattered
  `== Waiting` wake checks into one `Process::wake_eligible()` +
  a `trap_wants_mailbox` bit (an AwaitMailbox that only patches the send path
  silently hangs on DOWN/timeout arrivals). The prototype lane's survey
  (2026-07-03, findings doc on `perf/nif1-env-prototype`) counted ~18 real
  sites across six arrival kinds -- 2x the design's ~8 guess -- including
  THREE hand-rolled monitor-DOWN delivery paths; it also flagged that
  `ApplyFunWaiting` (a HO-BIF closure parked on receive) likely needs
  `wake_eligible()` coverage alongside `TrapWaiting` -- confirm during the
  build. The prototype CONFIRMED zero-cost Env (no fallback needed) with one
  refinement: Env is layer-5 generic over `BifProcess` (verbs join the
  trait; `apply` reaches `ProcessBifCtx` via a proven disjoint split
  borrow), not a concrete layer-6 type.
  **Acceptance gates**: the Env borrow-checker prototype against the nastiest
  `wants_process` BIFs (zero-added-cost is a REQUIREMENT, paper-validated
  only), and bench B1 (fast-entry regression: A/B interleaved old-vs-new
  codegen, any measurable regression blocks the merge) + B4 (full-entry cost,
  diagnostic) landing in the same commit family.
- **NIF-2 (S)** typed conversion: `FromTerm<'a>`/`IntoTerm` for the scalar +
  borrowing set (`&[u8]`/`&str` zero-copy from binaries), `#[derive]` on
  structs/enums (structs default map-shaped, enums default tagged-tuple;
  `#[term(...)]` overrides). The conversion layer NEVER creates atoms from
  decoded input (lookup-only; unknown atom = badarg -- untrusted input cannot
  grow the atom table). Gates: B2/B3 decode/encode parity vs hand-written
  `view()` matches + allocation-count asserts (borrows = 0 allocs).
  Ship the `dreamvm-test` embedded-VM facade (`Vm::headless()` + call +
  oracle replay) alongside so first-party surfaces dogfood it.
- **NIF-3 (M)** resources round two: `#[resource]` + typed `Resource<T>`
  downcast via `FromTerm`, per-type `on_owner_down(&self, owner: Pid)` hook
  (fires during the owner's exit sweep BEFORE any GC force_close; both
  idempotent; `T::drop` may run on any thread -- no Env access from Drop),
  `dream:resource_info/0,1` live counts. P3+P7 land here. Gate: B6 resource
  contention (diagnostic -> guidance).
- **NIF-4 (S/M)** dirty-scheduler mapping = DISCIPLINE, not substrate. The
  mechanism ships today (`trap_io(spawn_blocking(..))`).

  **NIF-4a -- cancel-on-drop token + trap-helper unification LANDED
  (2026-07-03, branch `nif4-dirty`).** The one real gap is closed: a
  `CancelToken` (`Arc<AtomicBool>`) + `CancelOnDrop` RAII guard in
  `dreamvm-resources::cancel` (std-only -- ADR 0002 keeps L5 sans-IO). The
  guard rides the trap future, so the scheduler's existing `pending_trap =
  None` teardown (kill / `interrupt_trap_with_exit_signal`) flips the token and
  a *checkpointing* closure bails instead of squatting a blocking-pool thread
  to natural completion. The four duplicated file `trap_io` helpers
  (`sync_datasync`, `advise_allocate`, `pread_pwrite`, plus the drifted
  synchronous-`block_in_place` `read_pos` variant that never actually trapped)
  collapse into one `dreamvm-bif-file::trap::trap_io_cancellable`. **Correctness
  subtlety fixed:** the guard is constructed OUTSIDE the async block (captured
  into the future at creation), because a kill can drop `pending_trap` before
  the trap future is ever polled -- a guard built inside the block would not
  exist yet and cancellation would silently never fire. Gates met: the
  kill-storm test (32 checkpointing closures, all killed, all bail promptly, 0
  run to completion, pool drains) + the B5 diagnostic bench
  (`benches/dirty_offload.rs`): cancellation poll ~0.4 ns; with a power-of-two
  mask, checkpointing every iteration is ~free (naive `i % n` is ~20x worse --
  gate cadence with a mask); offload round-trip floor ~3 us; crossover well
  above 1K elements (freeing the scheduler thread, not raw throughput, is the
  real driver). The BEAM deviation (exit-during-dirty -> `{error,closed}` where
  OTP delivers the op's result to a `trap_exit` survivor -- kept for signal
  promptness) is pre-existing in `interrupt_trap_with_exit_signal`; NIF-4a
  makes the abandoned closure's pool-thread reclaim prompt. Differential-
  excluded.

  **NIF-4b -- macro `schedule` codegen LANDED (2026-07-03, branch
  `nif4-dirty`).** `#[bif(schedule = "dirty_cpu" | "dirty_io")]` generates a
  shim that decodes each arg to its declared OWNED type via
  `dreamvm_nif::FromTerm` on the scheduler thread, then offloads the body to the
  blocking pool behind the NIF-4a cancellable trap (CancelToken + CancelOnDrop,
  guard outside the async block, `try_current` gating). The heap-independence
  concern that made this a fork is resolved by the owned-arg discipline:
  `Term`'s cons boxes are `Rc` (non-atomic) unless the `unsafe-arena` flip is
  on, so an input `Term` cannot cross the boundary -- but a `Vec<u8>` / `i64` /
  `String` decoded off it is genuinely owned + `Send + 'static`. "How the macro
  selects the per-arg conversion" = the declared param type's `FromTerm` impl. A
  borrowed param (`&[u8]`) is a COMPILE ERROR (aliases the term backing; cannot
  cross threads) with a spanned message + `compile_fail` fixture; `schedule` +
  `wants_process` is a compile error; no fast `_bif` entry (dirty returns
  `Trap`); a panicking dirty closure surfaces as `error:rust_panic`. Validated
  by trybuild: `compile_pass/dirty_bif` (the generated dirty code compiles AND
  runs its synchronous path), `compile_fail/dirty_borrowed_param`,
  `compile_fail/dirty_wants_process`. `async fn` sugar stays scoped OUT (no
  consumer; incompatible with `spawn_blocking`'s synchronous `FnOnce`). NIF-5's
  zstd `compress`/`decompress` are the first live dirty_cpu consumers.
- **NIF-5 (M per surface)** first consumers, resequenced: **zstd FIRST**
  (pure compute + binaries + exercises the dirty_cpu cancel token; crate
  intel: crate `zstd` = C-libzstd bindings, `ruzstd` = pure-Rust
  (decompression complete, compression slower) -- posture: pure-Rust default,
  C-backed escape hatch under ADR 0021 if the bench demands), then a **crypto
  streaming surface** (exercises `Resource<T>` + typed downcast +
  owner-down). **esock is OUT of the first wave** -- source-verified:
  `inet_backend` defaults to the classic driver, Bandit/thousand_island never
  call `socket:*`, DREAM's inet BIF shadow covers even the
  `{inet_backend, socket}` request, and faithful esock needs a two-phase
  select-token/retry protocol structurally unlike run-to-completion traps.
  It waits for a real `socket:*` consumer; budget L (minimal) to XL (parity)
  when it comes. Gate per surface: ADR 0008 differential + the B7 budgets
  (crypto-class within 1.5x of the C NIF on real BEAM, jiffy-class 2x).
- **NIF-6 (L, Tier-2 only)** curated `.so` loader: NOT scoped until the (C)
  trigger fires.

## Substrate changes the design requests (land with their chunks)

Shipped shapes changed where they'd cause friction, each gated by "no
significant perf regression":

1. Pool wrapper panics on `Trap`/`ApplyFunCall` -> the full entry carries all
   outcomes (NIF-1; gate B1/B4).
2. Hand-wired `PROCESS_BIF_REGISTRY` -> unified inventory registration with
   boot-time collision errors (NIF-1).
3. `RustProcess` trait -> `NativeProcess` (`init`/`handle_message(&mut Env)`/
   `terminate`; replies via `env.send`, the `Vec<Term>` return dies; system
   events arrive as PLAIN TERMS through handle_message, not a callback split;
   mailbox stays untyped Term with decode-at-receive ergonomics). Two shipped
   call sites migrate (process-tier chunk; P1 lands with it).
4. Hand-wired `try_intercept_*` -> declarative `NifPackageRegistration`
   (Tier-0 formalization; gate = existing package differentials).
5. Per-call-site native-first dispatch checks -> precedence at
   table-construction (NIF-0 decision; gate = dispatch micro-bench, removing
   per-call checks should only help).
6. `ProcessBifCtx` field sprawl (~24 Option fields) -> near-term Env wraps
   it; longer-term split into table + services struct (friction-only, no
   gate).
7. NativeProcess run-queue fairness (the per-slot side-Vec drive is not
   reduction-fair): DEFERRED -- the v0.8 default home for service-shaped Rust
   is the tokio-side erly-hosted path which never touches this drive; urgency
   follows the in-scheduler specialist model's consumer count.

## Attribution / value

Not a ratio lever -- success = **capability**: zstd round-trips
byte-identically; the chosen curve is correct; `notsup` count drops for the
surfaces v0.7 closes. Differential-test each surface (ADR 0008). Secondary:
v0.8 interop building cleanly on NIF-1 with NO new VM seams is the forward
proof the "one boundary" bet paid off (v0.8 = erly's gen_server/supervisor
cores wired onto the existing `DreamSubstrateTx` -- NOT gen_server sugar over
NativeProcess -- plus the Rust-calls-BEAM direction; designed, out of v0.7
scope).

## Risks

- The Env zero-cost claim is paper-validated only; the NIF-1 compile
  prototype is the acceptance test (fallback: macro-threaded capability
  params).
- A CPU-bound NIF ignoring the dirty contract freezes a scheduler thread
  (NIF-4 is correctness, not polish).
- Third-party native crates compile in with full VM access: "you compile it,
  you trust it" pre-1.0; no ambient authority outside `Env` keeps capability
  narrowing buildable later. Native crates are top-level-only deps (trust
  visible in review), never transitive.
- Every enabled surface owes an ADR 0008 differential pass.
- `panic = "unwind"` is a build prerequisite (the boundary's catch_unwind ->
  `error:rust_panic` isolation is load-bearing; abort profiles break a
  documented guarantee).

## Dependencies / sequencing

Built once with v0.8 interop as the known consumer. Narrow-`Term` (ADR 0013)
is settled; path (B) is insulated from the queued immediate-atoms/pids
follow-on by the trait boundary. Largely independent of the JIT and R6
levers -- its own track (R6 serving scale-out is parked as the next headline
behind it).

## Safe/unsafe

Path (B) is safe Rust at the boundary; the only FFI enters via curated
backing crates (ADR 0021 necessary-FFI carve-out, NOT ADR 0009 perf-unsafe),
module-isolated per the `dreamvm-bif-inet/raw_sockopt.rs` template.
