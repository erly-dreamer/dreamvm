# DREAM backlog

The durable queue: decided-but-not-yet-done work that is **not** the
current focus. The rolling plan -- *Now* plus the immediately-next item --
lives in `plan.md`; this doc holds everything queued behind it.

Division of labour:

- **Per-crate engineering detail** lives in each crate's
  `docs/crates/<name>.md` *Deferred* / *Out of scope* section. This doc
  carries a one-line survey pointer per such item.
- **Cross-cutting work** lives here in full.
- **Genuine open questions** stay in `plan.md` *Open questions*; this
  doc is decided-not-done only.

**Grooming** rides chunk boundaries: close done (delete entries; the
git log is the canonical history), reclassify stale, promote ripe,
force the question on anything parked across multiple audits with no
movement and no trigger. Without that grooming this doc becomes a
graveyard.

## How items are classified

Per `docs/stewardship/scope-and-completeness.md`, an entry is either:

- **BEAM-compat bug** -- DREAM's observable behaviour diverges from
  C BEAM on a real `.beam` input. Real Erlang/Elixir/Gleam programs
  rely on the OTP behaviour; DREAM is wrong. **Must fix; "no
  internal consumer yet" does not clear the deferral bar.**
- **Performance gap** -- DREAM's *result* is BEAM-faithful; the
  *cost* differs from OTP. Per `performance-bar.md` + simplicity's
  premature-optimization guard, these wait for a profile or a Z4
  budget miss. Legitimate deferral.
- **Engineering blocker** -- a concrete dependency (upstream API
  drift, layer cycle, missing tooling, ambiguous OTP source).
  Legitimate deferral with a named blocker.
- **Milestone prep** -- scheduled work for the next milestone gate.
  Not deferred, just sequenced.

## BEAM-compat bugs (bounded)

Each is a "OTP returns X, DREAM returns Y" gap. A reasonable
`.beam` file from real OTP code would observe the divergence.
Bounded = single chunk of work, no substrate prerequisites.

- **`error_logger:*` shims bypass the OTP handler chain.** Logger
  option (a) routed `logger:*` through the real handler chain via
  `dream_log_handler`, but the `error_logger:*_report/{1,2}`,
  `*_msg/{1,2}`, and `format/2` shims in `dreamvm-logging::bifs`
  still emit directly to `backend::emit`. The comment marks this
  as "legacy SASL shims for completeness / backwards compat in
  non-OTP-path test environments," but OTP maps `error_logger`
  calls to `logger` internally, so user handlers (e.g. Phoenix's
  `LoggerJSON`) DO see `error_logger`-routed crash reports on real
  OTP -- DREAM's behaviour diverges. `gen_server` / `supervisor`
  crash and progress reports take this path. **Fix:** drop the
  shims; let `error_logger.beam`'s user-module body run (it's a
  thin wrapper that calls `logger:log/3`). Same shape as logger
  option (a). Bounded once that pattern is established.

- **`undef` synthetic-top-frame carries arity (not args list) at
  11 of 15 raise sites.** The logger work fixed
  `CallExt` / `CallExtOnly` / `Apply` (4 sites) to pass the args
  LIST in `Exception::undef_with_mfa_no_interner`'s third element
  via `args_list_for_undef(arity)`, so OTP pattern-matchers
  expecting `[{Mod, Fun, [Args], _}|_]` see what they expect. The
  remaining 11 sites (CallFun arms, apply_fun arms, ApplyLast
  arms, autoload-failure arms) still pass arity. OTP would put the
  args list at all 15. Bounded: pull args from `x_regs[0..arity]`
  the same way `args_list_for_undef` does, at each remaining raise
  site. Grep `undef_with_mfa_no_interner` in
  `crates/dreamvm-interp/src/lib.rs`.

## BEAM-compat bugs (substantial substrate)

Each is a real architecture chunk -- not blocked, just substantial.
Scope each before opening as a chunk; they need real per-crate
scope-doc updates.

- **`apply_fun` cannot park on closure-side receive.** HO BIFs
  (`lists:foldl/foldr/map/foreach/...`, `maps:fold/map/filter/...`,
  `ets:foldl/foldr`) invoke the user fun via `BifProcess::apply_
  fun`, which runs a recursive `dispatch_loop` on the Rust stack.
  When the closure parks on a receive, the inner loop returns
  `Wait*` and `apply_fun_inner` converts it to
  `apply_fun_interp_fault`. **Fix:** trap-and-resume around
  `apply_fun`. When the inner loop returns `Wait*`, the HO BIF
  body saves its iteration state (current acc + remaining list/
  iter), returns a typed `Trap` up through `dispatch_loop`, the
  scheduler parks the process; on wake, `dispatch_loop` re-invokes
  the HO BIF with the saved state. Substantial: needs a new
  iteration-state shape per HO BIF, a Trap variant carrying the
  state, and `apply_fun` lifecycle integration with the scheduler.

- **`apply_fun_inner` runs with `preemptible = false`.** Closure
  bodies cannot honour `should_yield` at the reduction boundary
  -- a long-running fun monopolises a slot. Reduction *counting*
  fires; only the *yield action* is suppressed. **Fix:** same
  substrate as `apply_fun` trap+resume above; the trap path makes
  preemption safe inside HO BIFs because the BIF's iteration
  state is the saved continuation.

- **`bs_get_integer2` Unaligned deferral.** Non-byte-aligned
  binary inputs raise `UnsupportedInstruction` rather than
  failing the match. Real Erlang code using bit-syntax on
  sub-byte boundaries fails. Pinned by the "bitstring deferred"
  comment in `dispatch/binary.rs`. **Fix:** bit-level binary
  representation in `dreamvm-term` (see scope doc *Deferred*).

- **`telemetry:{attach,attach_many,detach,execute/{2,3},list_
  handlers}` are no-op intercepts.** Phoenix's request-logging
  handler, channel metrics, bandit's connection counters all
  silently see no events. **Fix:** either drop the intercepts
  and require `apply_fun` trap+resume (so the OTP telemetry
  handler chain runs), or replicate the handler dispatch inside
  the BIF (read the handler ETS table, invoke each handler's
  fun via apply_fun -- but apply_fun park is the same gap).
  Most BEAM-faithful: drop intercepts + land trap+resume.

- **`logger:macro_log/{3,4,5}` short-circuit -- CLOSED.** Option
  (a) landed: native `logger:*` chain-bypassing BIFs dropped,
  `logger.beam` drives the full handler chain, `dream_log_handler`
  installed at daemon/test startup. Phase 4 follow-up test
  `phase4_user_handler_fires_on_log_call` green.

- **`maps:fold/3` HO intercept removal exposes a different
  failure mode -- NOT the throw-out-of-fold hypothesis.** The
  prior session's hypothesis (throw-out-of-fold through
  `supervisor:find_child_by_pid/2` was the wedge) was tested with
  the standalone fixture at
  `crates/dreamvm-test-fixtures/sources/maps_fold_throw_probe.erl`
  + integration test at `crates/dreamvm/tests/maps_fold_throw_probe.rs`.
  With maps.beam preloaded and the intercept DROPPED, the probe
  returns `{found, b, 2}` correctly. **Throw-out-of-fold works.**
  The supervisor regression with the intercept dropped now
  presents as:
  `Exit { value: { {undef, [{gen_server, terminate, 9, []},
   {proc_lib, init_p_do_apply, 3, []}]},
   {gen_server, call, [Pid, which_children, infinity]} }}`
  -- a `gen_server:terminate/9` undef on the termination path. The
  `terminate/9` clause exists in `lib/stdlib/src/gen_server.erl`
  but is NOT exported. Some path is calling it externally
  (`Module:Fun`) rather than internally. The intercept was masking
  this. The wedge is in the gen_server termination / proc_lib
  trampoline interaction with the maps.beam fold path, not the
  throw mechanism. **Next step:** trace how `gen_server:terminate`
  is reached (a hot reload? an autoload after the fold? a different
  gen_server.beam between intercept-on and intercept-off?). Could
  be a real bug or a fixture mismatch. **Keep the intercept until
  this is diagnosed** -- the new failure mode is more specific and
  may yield a real fix.

## Performance gaps (wait for profile / Z4 budget miss)

Result is BEAM-faithful; cost differs from OTP. Per
`performance-bar.md` + simplicity's premature-optimization guard.
Each names the trigger that promotes it.

- **`bs_init_writable` size hint dropped -> O(N^2) append.** Visible
  BEAM semantics still match -- result is the same binary. Trigger:
  Z4 perf-budget miss on `<<Acc/binary, X>>` workloads (Phoenix
  chunked encoder, ETF encode of large iolists, anything
  hot-looping writable optimisation). Fix needs a mutable binary
  repr in `dreamvm-term` (scope-doc Open Question) or a buffer-
  coalescing fast path in `BinaryBuilder`.

- **`cached_module_repr` uses `Mutex<HashMap>` keyed on
  byte-pointer.** Brief lookup hold, but every concurrent
  `Scheduler::new` serialises on it. Trigger: adding a third
  embedded fixture, or a profile showing contention in `cargo
  test`'s parallel harness. Fix: per-fixture `OnceLock<Arc<
  ModuleRepr>>`.

- **Iter-30's refresh does `Arc::clone(ctx.module_table)` on every
  dispatch entry.** O(1) atomic increment but per-slot. If slot
  count dominates over a long daemon (~10^9 slots), the atomic ops
  could be measurable. Defer until a profile points at it.

- **`prepare_apply2_dispatch` allocates owned strings on every call
  for `closure_mod_name` / `closure_fun_name`** (used only by
  `trace_dispatch`). Trace-disabled cold path pays dead allocs.
  `Cow<'_, str>` or lazy formatter. Defer until profiling shows it
  matters.

- **`user_drv.beam` cannot be IR-lowered** (opcode 139
  `bs_skip_utf8`). Phase 3 sidestepped by `{nouser, []}` in
  synthesised `init:get_arguments/0`. Real CLI tools (Elixir's
  `IO` user-driver path, `mix release`) would surface this.
  Trigger: a real consumer path. Fix: bs_skip_utf8 IR lowering.

## Internal cleanup (engineering blockers)

In-DREAM cleanup blocked on concrete dependencies.

- **`dreamvm-term::float_fmt` retirement is blocked by a layer
  cycle.** `Display for Term` routes through `float_fmt` in
  `dreamvm-term`; the erly-side renderer would need
  `dreamvm-term -> dreamvm-etf -> erly-io-lib`, a real cycle.
  `io:format` already uses the erly renderer (Phase 1 DoD met).
  Retiring float_fmt proper needs the `Display` impl moved up the
  layer stack first.

- **`prim_file:get_cwd/0` calls `std::env::current_dir()` directly**
  rather than `erly_file_host_core::fs_ops`, because `fs_ops::get_
  cwd` takes a `FileRoot` and the daemon has no sandbox. Clean fix
  is an erly-side `fs_ops::cwd_raw()` helper. Not on the boot-path
  critical path; route to erly when erly is open for changes.

- **`#[bif]` macro requires hand-written registry entries in
  `dispatch.rs`.** Every BIF added in two places. A
  `distributed_slice` / `inventory` crate would let the macro emit
  the registry entry inline. Tooling refactor; gets more attractive
  as the BIF count grows.

- **`op_call_ext` and `op_call_ext_only` are each ~1000 lines** with
  12+ intercept families inline. Sub-extracting each intercept
  family into its own helper would collapse the two giant methods
  into a clean "try-intercept-then-fallback" cascade. The intercept
  helpers exist as free functions already; the extraction work is
  threading `&mut self` rather than passing
  `process / proc_ctx / bif_table` as separate args.

- **External-fun closure-resolution duplicate logic** lives in
  three places now (regular CallExt, `prepare_apply2_dispatch`,
  `apply_fun_inner`). Consolidating into a shared resolver is a
  worthwhile cleanup but no longer a latent BEAM-compat bug.

- **`export_registry` is a process-wide global with no purge,
  no per-Scheduler isolation, and `String` allocations on every
  `is_exported` call.** Introduced with the logger work to back
  `erlang:function_exported/3`. Three real issues: (1) `code:purge`
  / hot reload removes a function from a module but the registry
  entry survives forever (the crate doc acknowledges this as a
  v0.6+ concern); (2) two `Scheduler` instances in the same
  process share state -- a module loaded by Scheduler A is
  visible to Scheduler B's `function_exported` checks, which is
  incorrect (module tables are per-Scheduler); (3) every
  `function_exported/3` call does `(String, String, u32)`
  allocation for the HashSet lookup. **Fix:** move the registry
  to per-Scheduler state (the lower-layer crate doesn't have
  direct access, but a `&dyn ExportLookup` trait on
  `ProcessBifCtx` would work); switch to a borrow-keyed lookup
  to skip the allocs. File: `crates/dreamvm-bif-erlang/src/export_registry.rs`.

- **`init_otp_logger_ets` is implicit / non-uniformly called.**
  Only `Vm::run_scheduled` invokes it
  (`crates/dreamvm/src/lib.rs:573`). The Phase 4/5/test_helper
  paths that call `Scheduler::new` directly rely on
  `logger_server:init/1` populating the ETS table during the
  `KernelProcess(logger_server)` preamble. Works today by
  coincidence; brittle. **Fix:** call `init_otp_logger_ets`
  inside `Scheduler::new`, or expose a single canonical
  `Scheduler::with_otp_logger` constructor that every consumer
  uses.

- **`dream_log_handler` registration boilerplate is duplicated**
  across the daemon (`daemon_cmd.rs::run_node`) and every test
  that boots `:logger` (`phase4_elixir_boot.rs`,
  `phase4_user_handler_fires.rs`, `phase5_phoenix_boot.rs`). The
  preamble is identical: start `logger_server`, suppress the
  default `logger_std_h`, `logger:add_handler(dream_ring_buffer,
  dream_log_handler, #{})`. **Fix:** a single helper (e.g.
  `BootInstruction::PreambleStandardLogger` or a free function
  `make_logger_preamble() -> Vec<BootInstruction>`) consumed by
  all four sites.

- **`dreamvm-logging` crate is mostly dead post-option-(a).** The
  `bifs.rs` module dropped ~50 BIFs; only `error_logger:*` shims,
  the new `dream_internal:emit_log_event/1` chain bridge, and a
  pair of pure accessors remain. `ring`, `event`, `crashdump`,
  `level`, `backend` are still load-bearing for the ring buffer
  + crashdump path. **Fix:** scope-doc rewrite ("DREAM is a
  handler, not the BIF backend"); optional crate rename to
  `dreamvm-log-handler` for clarity. Inventory: nothing imports
  the dropped BIF helpers; the crate seam is the handler-side
  forwarder now.

## Known issues (latent)

Test infra glitches and design characteristics worth recording so
a cold pickup sees them.

- **`listen_adopts_epmd_creation_observed_by_peer` flakes under
  `just preflight`.** Crate: `dreamvm-node`, file:
  `tests/epmd_visible_node.rs`. The test self-allocates a free port
  for an `EpmdGuard` and runs an erly initiator that connects to
  the daemon. Failure mode under preflight: only the single test
  in its file failed; passes deterministically when run in
  isolation. Likely port-allocation race with other parallel
  `cargo test` workers also probing free ports. **Fix:** either
  serialise the EPMD tests (`#[serial]` + a global EPMD lock), or
  back the free-port helper with a system mutex during the bind
  window. Not blocking; documented so the next person who sees
  the flake doesn't waste time chasing a real bug.

- **`y_stack` latent slots are never freed pre-process-
  termination.** The y_top watermark refactor keeps slots above
  `y_top` in the underlying `Vec<Term>` so an inner-catch shrink
  followed by an outer-catch fire restores the pre-shrink values.
  GC roots include `y_stack[..max(y_top, max_catch_depth)]`, so
  latent slots may stay rooted for the life of a covering catch
  frame; once all such catches pop the slots are eligible but
  still NOT physically truncated until process termination. For
  typical processes this is bounded by the high-water Y-stack
  depth (small); for a long-running process that grows once and
  shrinks, the memory characteristic is "max-seen" not "current."
  Acceptable; flag for future cleanup if a profile shows it.

- **JIT y_stack runs on a separate model.** The interp's `y_top`
  watermark applies only to `ProcessImpl::y_stack`. The JIT's
  per-function execution carries its own `y_regs` / `y_len`
  pointer pair in `dreamvm-jit-cranelift::shims.rs`. The JIT path
  is per-function and does not currently support cross-catch
  unwinding from JIT-compiled code back into JIT-compiled code,
  so the same data-loss class doesn't apply -- but if the JIT ever
  grows that path, the watermark contract needs porting.

- **`maps:fold/3` wedge -- root cause uninvestigated.** The
  profile finding above (5000-yield retry still times out) ruled
  out reduction budget. The throw-out-of-fold pattern in
  `supervisor:find_child_by_pid/2` is the suspected wedge but is
  unconfirmed. A small standalone fixture
  (`maps:fold(Fun, Acc, Map) catch throw:R -> R`) compiled and
  run against the intercept-dropped path would either reproduce
  or rule out the throw hypothesis quickly.

## v0.5 milestone prep (Phase 6 / Phase 7 scheduled work)

Not deferred; scheduled for the milestone gate. These open as
their phase opens.

### Phase 6 prep

- **Phase 6.1 -- G1a endpoint-listens assertion + Phoenix Bandit
  bind.** Phase 6.0 daemon auto-start landed; the daemon boots the
  acceptance app via `--start dream_acceptance` /
  `[boot] start_apps`. Phase 6.1 binds Phoenix's Bandit HTTPS
  endpoint on the per-node port and extends G1a with an "expect
  endpoint listens" assertion so the acceptance harness verifies
  the daemon is actually serving HTTPS after boot (not just app
  booted). Separate step from the app boot tree.

- **G1b live-endpoint assertions.** Four `#[ignore]`-d tests in
  `crates/dreamvm-acceptance/tests/cluster.rs` flip one at a
  time as the live-endpoint surface comes online (Phoenix.PubSub.
  PG2 broadcast, Presence diff, session-token handoff, rolling
  reload).

### Phase 7 prep

- **Cold-start benchmark harness for Z4 perf.** Z4 gates the tag
  on `<100ms cold start`. Spawn one `dreamvm-cli daemon`, time
  until the HTTPS endpoint accepts a connection, report the
  duration. Measure the release binary, not `cargo run`.

- **Z4 perf workload definition for `<=1.5x C BEAM`.** Per
  `~/projects/dreamvm-docs/roadmap/discussion.md`: Phoenix-stack
  workload. Counter + PubSub broadcast is one candidate;
  `n_clients * m_messages` synthetic is another. Decide before
  Z4 opens so the comparison is reproducible.

- **G2 smoke-persona scripts.** Phoenix dev adopting DREAM;
  embedded operator deploying a daemon; evaluator reading docs
  cold. Land the prompts before Z5 readiness walks.

- **Quality tail (task IDs from earlier task-list):** pg churn
  hardening (#59), K1 robustness follow-ups (#62), match-spec
  `==` loose-equality verify/fix (#64), pdict-through-HO-BIF
  visibility (#69), async-IO delivery hardening (#35).

- **Next bif-gap-sweep batch.** The bounded BEAM-compat bugs
  list above (`float_to_binary` family, `binary_to_integer`)
  is the immediate batch; re-run the sweep after they land to
  surface the next cliff.

## v0.6+ (out of v0.5 scope)

Genuine v0.6+ work per `docs/design/02-roadmap.md`. Named here so a
cold pickup knows it exists.

- **Tier 2 JIT + ThroughputPolicy.** Headline is functional; the
  LiveView workload is IO/latency-bound. Measure on Tier 1 /
  LatencyPolicy; revisit on a real miss.
- **X-register file scale** (NaN-boxing / tagged pointer rep) and
  **true multi-scheduler execution.** v0.5 is single-scheduler +
  K1 trapping; multi-core matters for the perf number, not the
  gate.
- `erlang:error/3` EEP-54 (stacktrace enrichment).
- Dist malformed-peer-reason validation (multi-tenant).
- Send-to-registered-port delivery.
- Remote-process stacktrace.
- `binary_to_term [safe]` (multi-tenant).
- Port serialization (V4_PORT_EXT).
- `phash2` for funs / resources.
- `Signal::Down` producer.
- `io:format` `~p` / `~g` + group-leader polish.
- **Multi-tenant hardening** per `~/projects/dreamvm-docs/multi-
  tenant-security/`: per-tenant resource limits, sandbox primitives,
  trust-model migration from per-crate-tier to runtime-enforced.

## Methodology / cross-session observations

Not work items; design lessons that should bias future decisions.

- **Intercept-shadows-real-code is a recurring design debt
  pattern.** Each new BIF intercept should declare its
  trigger-to-remove in the comment ("remove when math:* lands");
  each intercept-removal should measure that the boot stays green
  AFTER removal, not just before. Instances landed this session:
  Elixir.Float intercepts dropped after math:* substrate. Pending:
  telemetry, re:import, logger:macro_log, rand:* (the iter-46
  stubs were replaced but the new impl is thread-local, see
  *bounded* list).

- **Parallel worktree dispatch needs a shared base commit.** Six
  worktree agents ran in parallel this session; each agent's
  worktree was forked from an outdated base (`1d78301`, which
  predated this session's backlog rewrite + Term::Drop work). Net
  effect: every cherry-pick into main hit a backlog.md conflict
  (six conflicts, all the same shape: agent had old backlog
  structure, HEAD had reorganised structure). Every cherry-pick
  also needed me to re-fix new `match X.0 {` partial-move sites
  the agent introduced. **For next parallel push:** rebase each
  worktree onto the current main HEAD before dispatching so the
  agents start from the same base as their target merge point.
  Run the Agent tool's `isolation: "worktree"` AFTER any
  refactor that touches many files is on main, not before.

- **Math agent went rogue.** The math:erf/erfc agent decided to
  `cd /home/devuser/projects/dreamvm` (main checkout) instead of
  its assigned worktree, landed its commit directly on main, and
  stashed the in-flight init_args agent's working-tree WIP to
  unblock its own build. Worked out (no lost work; clean commit),
  but the worktree-isolation contract is moot when agents
  unilaterally cd out of it. **Mitigation idea:** prompts should
  explicitly forbid `cd`-ing out of the worktree, OR the
  worktree should be set up with an env var the agent's prompt
  surfaces and re-checks before each Bash call.

- **Backlog grooming was happening in-place** (entries marked DONE
  but not deleted), turning the doc into a graveyard. Rule going
  forward: when an entry is done, delete it -- the git log is the
  history. This pass collapsed ~17 DONE-in-place entries.

- **"No internal consumer yet" is not a valid deferral reason for
  BEAM-compat behaviour.** Per `scope-and-completeness.md`: the
  audience is `.beam` files compiled by real Erlang / Elixir /
  Gleam, not DREAM's own roadmap. Watch for this anti-pattern
  reappearing.

## Standing background threads

Ongoing context for a cold pickup; each awaits a forcing function.

- **Phase 3-5 empirical loop.** The probe at
  `crates/dreamvm/tests/phase{3,4,5}_*_boot.rs` drives the OTP /
  Elixir / Phoenix application tree. Phase 5 closed on the regular
  gate. Phase 6 probe (G1b) is the next.

- **Erly drift watch.** `../erly` changes under us; build breaks on
  upstream API drift are expected -- accommodate minimally on the
  dreamvm side, do not fix erly, route genuine erly concerns to
  the erly workspace.

- **North star (post-v0.5).** Pure-Rust single-binary DREAM =
  erly's OTP-service hosts (on the `NodeSubstrate` seam) + DREAM's
  VM substrate. The Rust OTP services
  (supervisor / gen_server / `application_controller`) converge
  into erly over time. See ADR 0011, `docs/stewardship/
  erly-boundary.md`, `docs/crates/dreamvm-node-substrate.md`.
