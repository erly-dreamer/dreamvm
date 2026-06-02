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

- **`rand:*` state is `thread_local!`, not per-process.** The
  iter-46 stubs were replaced with real Xoshiro256++ (`aca8e26`),
  but the agent stored the PRNG state on a `thread_local!` Cell
  instead of OTP's `?SEED_DICT` (per-process pdict under
  `'rand_seed'`). On the current single-pool scheduler this
  approximates per-process semantics for the common case, but
  divergence is observable: (1) two processes time-sliced on the
  same scheduler thread share the seed and step each other's
  stream; (2) when multi-worker scheduling lands, a process that
  migrates between threads sees its stream reset. **Fix:** make
  the rand BIFs `wants_process = true` and read/write the seed
  via `ProcessImpl::pdict` under the `rand_seed` atom key
  (matches OTP's `seed_put`/`seed_get` in `rand.erl`). The agent's
  `rand_mod` doc-comment claimed this was captured here as a
  follow-up; it wasn't -- this entry now does it.

- **`spawn_opt(F, O)` apply-encoding falls back to `noproc` if
  `erlang.beam` isn't loaded.** Path B encodes the spawn intent
  as `erlang:apply(Fun, [])`. Production always autoloads
  erlang.beam so the child crashes with badarity as intended,
  but in a unit-test that doesn't preload erlang.beam the child
  exits with noproc (scheduler can't find apply/2's entry IP).
  Documented in the `d9caa64` commit body. **Fix:** either
  preload erlang.beam in the unit tests that touch this path, or
  switch to Path A (introduce `SpawnIntent::Fun { closure: ... }`
  variant). Path A is cleaner long-term; Path B was chosen for
  least disturbance.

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

- **`raise_exception` y_stack restore is data-lossy across an
  inner-catch shrink.** OTP's E-pointer model preserves Y-slot
  contents above the live E (reclaim is not deletion). DREAM's
  `Vec<Term>` y_stack truncates on `deallocate`, so when an inner
  catch's handler shrinks below an outer catch's recorded depth
  and re-raises, the outer catch's pre-shrink slot contents are
  physically gone. Iter 5's defensive fix EXPANDS y_stack back
  to the outer catch's depth padded with NIL -- handlers reading
  pre-catch Y values on the cross-shrink path see NIL. **Fix:**
  refactor y_stack to a `Vec`-backed buffer with a separate
  `y_top` watermark; `deallocate` moves the watermark and
  preserves data above; `op_catch` records the watermark, not
  the Vec len; `raise_exception` restores the watermark.

- **`bs_get_integer2` Unaligned deferral.** Non-byte-aligned
  binary inputs raise `UnsupportedInstruction` rather than
  failing the match. Real Erlang code using bit-syntax on
  sub-byte boundaries fails. Pinned by the "bitstring deferred"
  comment in `dispatch/binary.rs`. **Fix:** bit-level binary
  representation in `dreamvm-term` (see scope doc *Deferred*).

- **`Term::Repr::Cons` has a recursive auto-derived `Drop`.** A
  list of ~50k elements overflows Rust's default 8MB stack on
  cleanup. Violates `resilience.md`'s "no VM crashes on valid
  input." Affects every site that builds and drops a long list:
  `binary_to_list`, ETS keys, mailbox queues, `lists:seq/2`
  results. **Fix:** manual `Drop` impl on `Repr` (or a newtype
  wrapper) that walks the cons spine iteratively and drops cells
  in-place. Same pattern would apply to `Repr::Map`/`Repr::Tuple`
  if those grow deeply nested, but those are `Vec`-bounded so
  `Cons` is the immediate concern.

- **`telemetry:{attach,attach_many,detach,execute/{2,3},list_
  handlers}` are no-op intercepts.** Phoenix's request-logging
  handler, channel metrics, bandit's connection counters all
  silently see no events. **Fix:** either drop the intercepts
  and require `apply_fun` trap+resume (so the OTP telemetry
  handler chain runs), or replicate the handler dispatch inside
  the BIF (read the handler ETS table, invoke each handler's
  fun via apply_fun -- but apply_fun park is the same gap).
  Most BEAM-faithful: drop intercepts + land trap+resume.

- **`logger:macro_log/{3,4,5}` short-circuit the OTP handler
  chain.** DREAM's BIFs emit to `backend::emit` and return ok;
  Phoenix's `LoggerJSON.Formatters.Basic`, Elixir's
  `:logger_std_h`, etc. silently never fire. **Fix:** either
  (a) drop the BIFs and let `logger.beam` body run, or
  (c) replicate the filter/handler chain inside `do_log` so
  DREAM's BIF is observably equivalent. **Pre-investigation done
  this session** (was the `error_logger:limit_term/1` autoload
  failure entry): the macro_log spike (commit `1c52e2f`, reverted)
  was *not* an autoload bug -- `error_logger.beam` LOADS cleanly
  (pinned by `phase3_otp_module_loadability` test). The
  spike-failing supervisor tests used `build_gen_server_vm` which
  doesn't configure a code path, so when `proc_lib:crash_report`
  called `error_logger:limit_term/1` autoload signalled but the
  scheduler had nowhere to load from -- `autoload_already_failed`
  hint set, retry undef'd. Fixed in `build_gen_server_vm` by
  preloading `error_logger.beam` (same pattern as the other OTP
  modules). Production (Phoenix boot) already has a code path so
  autoload would just work. **Net:** (a) is the right end state;
  the prerequisite work is just deciding between (a) and (c) at
  the design level -- there's no longer a substrate gap blocking.

- **`re:import/1` returns a never-matching `mp()`.** Elixir
  regex literals compiled with OTP 27 embed as
  `{re_exported_pattern, _, _, _, SerializedBlob}` and
  `Elixir.Regex.safe_run/3` invokes `:re.import/1` to
  re-compile. DREAM has no PCRE-blob decoder; the intercept
  returns `\b\B` (impossible by construction) so all such
  imports observably `nomatch`. **Fix:** either (a) decode the
  OTP-27 PCRE-exported blob (substantial -- needs the PCRE
  binary format), or (b) teach Elixir.Regex to re-compile from
  `source` even on the exported-pattern path (smaller -- a
  runtime patch / DREAM-side intercept).

- **`maps:fold/3` dispatches to a HO-BIF intercept that
  bypasses `maps.beam`'s user-module body.** The other 10
  `maps:*` HO BIFs were neutralised (kernel boot fine without
  them); only `maps:fold/3` stays intercepted because the
  user-module body uses `erts_internal:map_next/3` which DREAM
  has not implemented. **Fix:** implement the
  `erts_internal:map_next/3` map iterator protocol in
  `dreamvm-bif-erlang` + the supporting iterator term in
  `dreamvm-term`. Then drop the `maps:fold/3` intercept so
  user-module `maps.beam` wins.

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

- **`op_call_fun` / `op_call_fun2` near-duplicate dispatch arms**
  (~100 lines each, three-step dance: bif_table, process_bif_table,
  module_table, fall-through). A `dispatch_external_fun` helper
  returning `Result<DispatchStep, InterpError>` collapses the
  duplication.

- **`dispatch_code_bif::ensure_loaded` does the `splice` +
  `loaded_modules` push as two separate steps** under the same
  `if let Some(dm) = ...` arm. A `splice_and_track(ctx, dm)`
  helper at both `ensure_loaded` and `load_file` would centralise
  the contract.

- **`ProcessTable::is_alive` uses `matches!` instead of exhaustive
  `match`.** New `ProcessStatus` variants silently default to
  not-alive. The docstring claims downstream callers would fail
  to compile -- only true where they themselves do an exhaustive
  match. The predicate itself doesn't force a decision. Replace
  with `match proc.status { Created | Runnable | Running |
  Waiting | TrapWaiting | Hibernated => true, Exiting(_) |
  Exited => false }` so the compiler refuses to silently
  classify a new state. Cheap fix; do alongside any future
  ProcessStatus addition.

- **`bif_spawn_opt_2_inner` interns "erlang" and "apply" via
  `AtomTable::default()`** (throwaway tables) to build the
  apply-encoded SpawnIntent. Works because `AtomIndex::eq`
  compares the canonical `erly_symbols::Atom` only (`ADR 0004`),
  not the packed bits -- but the resulting AtomIndex carries
  meaningless packed.index/generation. Cleaner: thread the real
  AtomTable in, or use `erly_symbols::Atom::from_utf8` +
  `AtomIndex::pack(atom, 0, 0)` directly (the packed bits are
  never read off `SpawnIntent`).

- **External-fun closure-resolution duplicate logic** lives in
  three places now (regular CallExt, `prepare_apply2_dispatch`,
  `apply_fun_inner`). Consolidating into a shared resolver is a
  worthwhile cleanup but no longer a latent BEAM-compat bug.

## v0.5 milestone prep (Phase 6 / Phase 7 scheduled work)

Not deferred; scheduled for the milestone gate. These open as
their phase opens.

### Phase 6 prep

- **Phase 6.0 -- daemon-boot of the Phoenix app.** Each `dreamvm-
  cli daemon` must boot the acceptance app at startup (today the
  daemon only stands up cluster substrate). Phase 5's
  `phase5_phoenix_boot.rs` proves the in-process path; Phase 6.0
  wires it into the daemon. CLI grows an auto-start declaration
  (`dream.toml` key or `--start` flag); daemon runs the boot
  script at startup before entering the cluster run loop. G1a
  gains an "expect endpoint listens" assertion.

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
