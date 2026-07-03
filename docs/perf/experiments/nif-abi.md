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
  mechanism ships today (`trap_io(spawn_blocking(..))`); NIF-4 adds macro
  codegen for `schedule = "dirty_cpu"|"dirty_io"` + `async fn` sugar, and the
  one real gap: a cancel-on-drop token (dropping `pending_trap` DETACHES the
  spawned task; a killed process's CPU closure otherwise squats a
  blocking-pool thread to natural completion; a kill storm turns that into
  submission latency for every dirty/file op). Macro-enforced type discipline:
  borrowed params are a compile ERROR on dirty classes -- closures cross
  threads with owned data + the token only, no `Env`. One deliberate
  documented BEAM deviation (exit-during-dirty: DREAM interrupts the trap and
  delivers `{error,closed}` where OTP delivers the op's result to a trap_exit
  survivor -- kept for signal promptness, excluded from differential suites).
  Gates: B5 (round trip + offload crossover + checkpoint overhead -> the
  documented guidance numbers) + a kill-storm test (blocking pool drains
  promptly with checkpointing closures).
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
