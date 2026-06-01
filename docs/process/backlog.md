# DREAM backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. That is
  the source of truth and where an agent working the crate will find it
  in context. This doc carries a one-line **survey pointer** per such
  item so there is a single place to triage "what is queued," without
  duplicating detail (and letting it drift).
- **Cross-cutting work** (no single scope-doc home) lives here in full.
- **Genuine open questions** (undecided, not yet committed work) stay in
  `plan.md` *Open questions*; this doc is decided-not-done only.

**Grooming** rides milestone boundaries (and the occasional
maintainer-triggered cross-cutting audit). Close done, delete stale,
promote ripe, and force the question on anything parked across multiple
audits with no movement and no trigger: it is either out-of-domain (state
that and drop it) or it gets scheduled. Without that grooming this doc
becomes a graveyard.

## Cross-cutting work

### Phase 3 design-pass follow-ups

Captured during the iteration-5 + design-pass + iteration-6-prep work;
each one was flagged in a session retrospective and routed here pending
schedule.

- **`erlang:apply/3` does not trigger auto-load on an unknown module
  (iteration 6's structural blocker).** The intercept in
  `dreamvm-interp/src/lib.rs` (both the call and tail-call arms, around
  the `if !dispatched { raise_exc!(undef) }` fallback) raises `undef`
  immediately when `dest.module` is absent from `ctx.module_table`.
  Regular `CallExt` has `signal_autoload!` for the same case (returns
  `InterpError::ModuleNotLoaded { resume_ip }`, scheduler loads the
  `.beam`, retries the same opcode). Mirror the pattern in both apply/3
  arms with `resume_ip = process.ip` so the retry re-runs the same
  apply with the now-loaded module. **Closes the structural half of
  iteration 6** (the BIF half is `ets:whereis/1`); after this lands the
  probe's stack will actually descend into `logger_server` / `gen_server`
  / `proc_lib` and the next real BIF gap will surface.

- **`ets:whereis/1` missing (Phase 2 survey P2).** Dispatch trace named
  it inside `logger_config:new/1`
  (`~/github/erlang/otp/lib/kernel/src/logger_config.erl:49`); already
  flagged at `docs/process/phase2-bif-survey.md:586`. Implement after
  apply/3 auto-load so the chain actually descends far enough to
  exercise it from the probe.

- **`drain_spawn_intents` `code_server.lookup_current` fallback is now
  dead.** Added during the design pass to compensate for the missing
  `loaded_modules` drain. The drain (which also landed in the design
  pass) runs BEFORE `drain_spawn_intents` in the slot-end batch, so the
  primary `self.module_table.get` lookup always succeeds for same-slot
  loads. The fallback never fires; `register_module` would be a no-op
  re-insert if it did. Delete to keep the resolution chain clean and
  make the actual invariant ("loaded_modules drain happens before
  drain_spawn_intents") load-bearing rather than belt-and-suspenders.

- **`BuildStacktrace` opcode has no dedicated test.** The integration
  test in `boot_executor.rs::phase2_executor_surfaces_apply_crash`
  catches the fix at end-to-end level, but a direct unit test would
  prevent the v0.4 `x_regs[0] = Nil` placeholder from sneaking back.
  Cheap fixture: one-function module with
  `crash() -> try error(boom) catch C:R:S -> {C, R, S} end.`; run via
  `Vm::call`, assert `S` is a non-empty list containing a frame whose
  first two elements name the crash MFA. Cheap insurance against a
  regression that already caused real harm.

- **`cached_module_repr` uses `Mutex<HashMap>` keyed on byte-pointer.**
  Brief hold (lookup + Arc clone), but every concurrent `Scheduler::new`
  serialises on it. Per-fixture `OnceLock<Arc<ModuleRepr>>` would be
  lock-free after the first init. **Trigger:** adding a third embedded
  fixture (currently two: `dreamvm_app_master` + `dreamvm_boot_driver`),
  or a profile showing the contention is real in `cargo test`'s parallel
  harness.

- **`build_stacktrace_term` doc needs the cross-module-only caveat.**
  Stack traces only include frames from `call_stack` (cross-module
  return frames); intra-module local calls don't push frames, so a deep
  intra-module chain shows up as a single innermost frame plus the
  cross-module callers. A real fix is bigger (push-on-call-local with
  reduction-cost implications and OTP-matching behaviour); documenting
  the limitation in the rustdoc would save the next reader the "why
  doesn't the trace show this function I called?" detour.

- **`dispatch_code_bif::ensure_loaded` does the `splice` + `loaded_modules`
  push as two separate steps** under the same `if let Some(dm) = ...`
  arm. Easy to forget one when adding a new intercept (e.g. a future
  `code:atomic_load/1`). A `splice_and_track(ctx, dm)` helper used at
  both `ensure_loaded` and `load_file` would centralise the contract.
  Cosmetic refactor; do alongside any future code:* intercept addition.

### Phase 3 iter 11: cross-module exception propagation (active blocker)

The phase3 probe's apply returns normally but `is_running("kernel")`
stays false. Iter 11 diagnostic instrumentation isolated the chain:

1. `logger:internal_init_logger/0` calls `logger:set_handler_config(
   simple, filters, ...)`.
2. The set_config gen_server call validates the filters' formatter:
   `logger_server:check_formatter/1` invokes `Mod:check_config/1` on
   the formatter; that raises `error:undef` because DREAM doesn't
   have `logger_formatter:check_config/1` (the OTP body is in
   `logger_formatter.beam` -- autoload would work but the surface is
   not yet wired into the BIF table or the formatter resolution).
3. `check_formatter` catches the undef and throws `{callback_crashed,
   {error, undef, []}}`; the handle_call body catches the throw and
   returns `{error, {callback_crashed, ...}}` as the gen_server reply.
4. `internal_init_logger`'s `case set_handler_config of ok -> ok;
   {error, {not_found, simple}} -> ok end` has no clause for
   `{error, {callback_crashed, ...}}` -> raises `case_clause` error.
5. **The actual bug:** that `case_clause` error should propagate up
   through `kernel:start/2` and be caught by `master_init`'s
   `(catch apply(Mod, start, [Type, Args]))` -- but it isn't. The
   master process dies with the error escaping as a process exit;
   `boot/4`'s init_loop receives the EXIT, returns `{error, _}`, and
   `application:ensure_all_started` propagates the error.

Self-test inside `master_init` confirmed that try-catch *does* fire
for errors raised in the master's own frame -- so DREAM's basic
try-catch is fine. The bug is specifically in exception propagation
across `apply/3`-dispatched cross-module call frames.

Two fix axes (likely both needed):
- **`apply/3` exception propagation.** Investigate the apply/3
  intercept's frame push vs `raise_exception`'s
  `crosses_apply_fun_barrier` check. The likely root cause is that
  the iter-6 apply/3 frame push uses the regular ReturnFrame shape,
  but some intermediate dispatch in the kernel:start chain pushes
  an `APPLY_FUN_RETURN_SENTINEL` that confuses the depth check, and
  the exception is dropped instead of being re-raised in the outer
  loop.
- **`logger_formatter:check_config/1` (downstream).** Wire it as a
  native BIF (cheap stub returning `ok`) so the formatter
  validation passes and `callback_crashed` doesn't arise in the
  first place. This doesn't fix the underlying bug but lets
  iter 11 reach the next surface.

The smoke test at `crates/dreamvm/tests/phase3_otp_module_loadability.
rs` pins the OTP modules DREAM expects to lower; add a `logger_formatter`
entry once the BIF lands. The iter-11 reproduction lives in
`crates/dreamvm/tests/phase3_otp_boot.rs` -- it stays `#[ignore]`d
until both fixes land.

### Architecture follow-ups (carried from plan.md *Recent discoveries*)

- **`dreamvm-term::float_fmt` retirement is blocked by a layer cycle.**
  The Phase 1 scope doc called for retiring `float_fmt` on contact with
  the `erly-io-lib` adoption, but `Display for Term` routes through
  `float_fmt` in `dreamvm-term`, which is below `dreamvm-etf` (which
  depends on `dreamvm-term`). Routing `Display` through `erly-io-lib`
  would need `dreamvm-term -> dreamvm-etf -> erly-io-lib`, a real
  cycle. The `io:format` boot-path consumer already uses the erly
  renderer (which is what Phase 1's DoD needed); retiring `float_fmt`
  proper needs the `Display` impl moved up the layer stack first.
  Logged in `docs/crates/dreamvm-bif-erlang.md`.

- **`prim_file:get_cwd/0` calls `std::env::current_dir()` directly**
  rather than `erly_file_host_core::fs_ops`, because `fs_ops::get_cwd`
  takes a `FileRoot` and the daemon has no sandbox. A tiny leak of
  file-host semantics into DREAM; the clean fix is an erly-side
  `fs_ops::cwd_raw()` helper. Not on the boot-path critical path.

- **Phase 1's "application:load reads a real .app off disk without
  undef" DoD is only verified at the BIF level.** The full traversal
  (`application_controller -> prim_consult -> erl_scan/erl_parse`)
  lights up in the empirical Phase 3 boot loop once kernel/stdlib are
  lazy-loaded. The `phase1_*` tests in `dreamvm::tests` prove the BIF
  surface end to end from interpreted Erlang; the interpreted
  `erl_scan` / `erl_parse` leg is Phase 3's surface and will surface as
  iteration N when the loop reaches it.

- **`prim_file:set_cwd/1` has no body-level test.** The dispatch wiring
  + path extraction are covered by the other tests; the actual
  `std::fs` call is not, because `set_cwd` mutates global process state
  and would race with parallel test execution. Acceptable at v0.5 (the
  body is a one-line `std::env::set_current_dir` + `io_error_to_posix`
  mapping -- both exercised elsewhere); revisit if a real consumer
  surfaces.

### Phase 7 quality tail (decided; not on the critical path)

These were named in plan.md *Eventually* before the Phase 3 design pass.
They are decided-not-done and sequenced post-headline. Open task IDs in
parentheses match `Task-list reconciliation` in `plan.md`.

- pg churn hardening (#59).
- K1 robustness follow-ups (#62).
- Match-spec `==` loose-equality verify / fix (#64).
- Pdict-through-HO-BIF visibility (#69).
- Async-IO delivery hardening (#35).

### v0.6 deferrals (engineering reasons in scope docs)

Carried from plan.md; off the v0.5 boot critical path.

- **Tier 2 JIT** and **ThroughputPolicy.** The headline is functional;
  the LiveView workload is IO/latency-bound. Measure on Tier 1 /
  LatencyPolicy; revisit on a real miss.
- **X-register file scale** (NaN-boxing / tagged pointer rep) and
  **true multi-scheduler execution.** v0.5 is single-scheduler + K1
  trapping; multi-core matters for the perf number, not the gate.
- `erlang:error/3` EEP-54.
- Dist malformed-peer-reason validation (multi-tenant / v0.6).
- Send-to-registered-port delivery.
- Remote-process stacktrace.
- `binary_to_term [safe]` (multi-tenant / v0.6).
- Port serialization (V4_PORT_EXT).
- `phash2` for funs / resources.
- `Signal::Down` producer.
- `io:format` `~p` / `~g` + group-leader polish.

## Known bugs (latent)

- **`spawn_opt(F, O)` with `fun_arity != 0` raises `badarg` at the
  parent.** OTP semantics: the spawn succeeds (returns the pid) and
  the child crashes with `{badarity, {F, []}}` when its first action
  -- `apply(F, [])` -- mismatches the fun's arity. The
  observable difference is whether the caller sees an exception or
  not. The current native BIF rejects `fun_arity != 0` synchronously
  for simplicity; matching OTP needs either a `SpawnIntent::Fun`
  variant (closure-body spawn) or encoding the spawn as
  `erlang:apply/2` MFA with `[F, []]` as args and relying on the
  apply/2 intercept at the child's entry. In practice no
  Phoenix/LiveView code spawns a fun with non-zero arity via
  `spawn_opt/2`; the divergence is a paper cut, not a blocker.
  Triggered when an OTP behaviour we don't yet exercise uses this
  shape, or before the v0.5 close-out smoke runs against
  third-party libraries.

- **`erlang:apply/3` inside `apply_fun`-spawned dispatch loops cannot
  cross-dispatch into user modules.** The iter-6 apply/3 intercept's
  "no `proc_ctx`" path (the recursive `dispatch_loop` spawned by
  `apply_fun`) handles BIF-table dispatch but falls back to
  `process.module_table` for user-module dispatch. A closure body
  that calls `apply(M, F, [...])` for a module M other than its own
  defining module would dead-end with `badarg`. Latent because no
  closure body in the boot path does cross-module apply via apply/3
  -- but the moment one does, it's a silent gap. Fix is to thread
  the cross-module dispatch path the same way the closure's defining
  module is.

- **`#[bif]` macro requires hand-written registry entries in
  `dispatch.rs`.** Every BIF is added in two places (the `#[bif]`
  annotation generates the `_inner` function; the registry entry in
  `dispatch.rs` wires it into `BIF_REGISTRY`). A
  `distributed_slice` / `inventory` crate would let the `#[bif]`
  macro emit the registry entry inline. Tooling refactor that gets
  more attractive as the BIF count grows; not urgent at v0.5.

- **`erlang.beam` from OTP 28 cannot be IR-lowered** (uses
  `bs_get_binary2`, an older binary-match opcode the DREAM lowerer
  doesn't handle; modern OTP modules emit `bs_match` instead, which
  IS supported). For v0.5 this is fine: every `erlang:*` BIF DREAM
  needs is a native BIF that short-circuits before the autoload
  would have run, and the few `erlang.erl` Erlang-body wrappers
  (spawn_opt/2, etc.) we have native equivalents for. Trigger to
  fix: Phase 4 / Elixir boot hits an `erlang.erl` wrapper we
  haven't implemented natively, OR the `bs_get_binary2` opcode set
  surfaces in another module on the boot critical path. Pinned by
  the smoke test at `crates/dreamvm/tests/phase3_otp_module_loadability.
  rs` (the smoke test fails loudly if erlang.beam suddenly starts
  loading or fails with a different reason). The full fix is the
  pre-OTP-26 binary-match opcode family
  (`bs_get_binary2`/`bs_get_integer2`/`bs_skip_bits2`); the new
  `bs_match` family already lands them in combined form.

## Per-crate deferrals (survey pointers; detail in each scope doc)

(populate as scope-doc *Deferred* sections accumulate; today the only
cross-cutting per-crate item is `dreamvm-term::float_fmt`, captured above
under Architecture follow-ups because its blocker is workspace-wide)

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Phase 3 empirical loop.** The probe at
  `crates/dreamvm/tests/phase3_otp_boot.rs` drives
  `application:ensure_all_started(kernel)` and panics with the current
  iteration's surface; each iteration is one commit. The `Now` item in
  `plan.md` names the current iteration; the queue of iterations is the
  loop itself, not enumerated in advance.
- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift (removed variants / new fields / changed sigs) are
  expected -- accommodate minimally on the dreamvm side, do not fix
  erly, route genuine erly concerns to the erly workspace. The
  erly-prep this program assumes (`NodeSubstrate` seam,
  `erly-file-host`, `erly-io-lib` consumption) is coordinated through
  the erly workspace.
- **North star (post-v0.5).** The pure-Rust single-binary DREAM =
  **erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's VM
  substrate.** The Rust OTP services
  (supervisor / gen_server / `application_controller` logic) converge
  into erly over time; `dreamvm-application` is
  temporary-pending-convergence. DREAM's scheduler / process-table
  implement `NodeSubstrate`; the Cargo-feature build that excludes the
  OTP-interp boot path is the single-binary build. See ADR 0011,
  `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`,
  `docs/design/02-roadmap.md`. Awaits the v0.5 headline; tracked here
  so a cold pickup knows it exists.
