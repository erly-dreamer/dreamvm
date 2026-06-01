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

- **`cached_module_repr` uses `Mutex<HashMap>` keyed on byte-pointer.**
  Brief hold (lookup + Arc clone), but every concurrent `Scheduler::new`
  serialises on it. Per-fixture `OnceLock<Arc<ModuleRepr>>` would be
  lock-free after the first init. **Trigger:** adding a third embedded
  fixture (currently two: `dreamvm_app_master` + `dreamvm_boot_driver`),
  or a profile showing the contention is real in `cargo test`'s parallel
  harness.

- **`dispatch_code_bif::ensure_loaded` does the `splice` + `loaded_modules`
  push as two separate steps** under the same `if let Some(dm) = ...`
  arm. Easy to forget one when adding a new intercept (e.g. a future
  `code:atomic_load/1`). A `splice_and_track(ctx, dm)` helper used at
  both `ensure_loaded` and `load_file` would centralise the contract.
  Cosmetic refactor; do alongside any future code:* intercept addition.

- **`init:get_argument/1` answers `error` for every flag.** iter 18's
  intercept hardcoded `error` as the default because DREAM has no
  command-line state plumbed to the dispatcher. peer:supervision_child_spec/0
  -- the only current consumer -- needs `error` for the `user` flag,
  which matches today's answer. Future consumers (Phoenix release-mode
  reads `progname`/`home`/`root`/`boot`/`cookie`; some OTP libs read
  feature flags via `init:get_argument(feature)`) will need real
  values. **Plumb-in point:** extend `init_get_argument_answer(flag)`
  to take a second arg `args: Option<&InitArgs>` where `InitArgs`
  carries a `HashMap<String, Vec<Vec<String>>>` (OTP's "list of value-
  lists per flag" shape; see `erly_config::VmArgs::flags_named`). The
  Scheduler holds it; dreamvm-cli populates from parsed VmArgs. **Why
  not now:** speculative plumbing without a real consumer risks
  reshaping on first use (per `docs/crates/dreamvm-loader.md`'s
  rationale for deferring fields with no consumer). The empirical
  loop will name the first concrete consumer; iter that lands it
  designs the struct.

- **`bs_init_writable` size hint is silently dropped (O(N^2)
  append-binary perf).** OTP's `erts_bs_init_writable` allocates a
  refc binary with `orig_size` rounded up from the X(0) size hint
  and marks it `BIN_FLAG_WRITABLE`; subsequent `bs_create_bin`
  segments tagged `append_string_to_writable` mutate the same buffer
  in place, making `<<Acc/binary, X>>` build loops run in O(N).
  DREAM's `Repr::Binary(Vec<u8>)` is immutable; every append copies,
  collapsing tight build loops to O(N^2). Visible BEAM semantics
  still match -- the result is the same binary -- so this is a perf
  gap, not a correctness one. **Trigger to fix:** a Z4 perf-budget
  miss on `<<Acc/binary, X>>` heavy workloads (Phoenix's chunked
  encoder, ETF encode of large iolists, anything that hot-loops the
  writable optimisation). Requires either a mutable binary repr
  variant in `dreamvm-term` (a meaningful design change behind a
  scope-doc *Open question*) or a buffer-coalescing fast path at
  the `bs_create_bin` builder level (lighter weight: detect the
  Append-then-Append pattern in `BinaryBuilder` and pre-size the
  Vec).

- **Run `cargo xtask bif-gap-sweep` before each iter that adds a
  BIF.** The sweep enumerates `erlang:*` MFAs that DREAM's
  `BIF_REGISTRY` is missing but OTP `.beam` modules import. Recent
  iters (17b, 19, 22, 23) each surfaced one numeric/binary BIF and
  added it singly -- the sweep would have batched `trunc`/`-`/`round`
  (plus `abs/1`, `ceil/1`, `floor/1`, `bitstring_to_list/1`, ...)
  into a single "numeric BIF gap-fill" commit. The empirical-loop
  "one primitive per iter" discipline still makes sense for
  *dispatch-level* gaps (the intercept arms each carry behaviour
  that needs unit-testing) but BIF additions are mechanical (body
  + cost + registry slot + wiring test) and can batch. **How:**
  before opening a new BIF chunk, run the sweep, grep for likely
  boot-path consumers (high caller count, called from kernel/
  stdlib), and queue them together. Latest snapshot (June 2026):
  163 erlang:* BIFs missing across 1310 OTP modules; high-caller
  tail includes `erlang:apply/{2,3}`, `binary_to_list/{1,3}`,
  `atom_to_binary/{1,2}`, `binary_to_integer/{1,2}`, `floor/1`,
  `ceil/1`, `abs/1`. **Anti-pattern to avoid:** Adding BIFs from
  the sweep without a known consumer -- the sweep is a forward
  indicator, not a backlog. Use it to prioritise what's likely
  to land next, not to pre-emptively implement everything.

- **`just gate` runs no tests, so test regressions slip past local
  commits.** Iter 22's BIF-index insert silently broke the
  `factorial_ir_matches_golden_snapshot` test; the regression went
  un-noticed through iters 22/23 because `just gate` runs only
  fmt + clippy + check-layers, and `just preflight` (which DOES
  run `cargo test --workspace`) is documented as a pre-push gate
  rather than a pre-commit one. **Fix:** add a thin `just check`
  recipe between gate and preflight that runs gate + a fast
  `cargo test --lib --tests --quiet` (skips doctests + the slow
  JIT unsafe test). ~10s runtime; catches test regressions on the
  local-commit workflow without the full preflight overhead.
  Document in `justfile` + `bootstrap.md`'s environment-setup
  section. The Round 1 metadata refactor caught the iter-22
  regression accidentally (workspace tests ran while I was
  exercising other parts); a `just check` recipe would have
  caught it at iter 22's commit instead.

### Phase 3 iter-36 follow-up items (raised but not landed)

Identified during the iter-24-35 retrospective + the iter-36 follow-up
commits. The five biggest items (pre_loaded list, root derivation,
apply/2 dedup, dispatch trace pid, wedge process snapshot) landed in
iter-36; remaining items are tracked below. After the iter 36/37/38
diagnostic landing + this iter's follow-up sweep:

- **DONE (this iter)** -- `init:get_arguments/0` includes
  `{mode, ["embedded"]}` for parity with `init:get_argument/1`.
- **DONE (this iter)** -- `whereis_returns_tid_for_named_table`
  renamed to `whereis_resolves_named_table_to_tid` with a comment
  about the iter-32 `ets:new` return-shape change.
- **DONE (iter 36)** -- `render_process_snapshot` no longer shows the
  `application_controller` placeholder as `Runnable module=<no-task>`;
  it is labelled `kind=placeholder` explicitly.

Still open:

- **`set_trace_pid(Some(_))` never gets a clearing call.** The
  thread-local pid set at `dispatch_loop` entry persists across the
  loop's exit. If a test or non-dispatch code path later calls
  `trace_dispatch(...)` (e.g. from a BIF body invoked outside a
  scheduler slot), the wrong pid attaches to the line. Fix: wrap the
  `set_trace_pid(Some(...))` in a `DispatchTraceGuard` struct whose
  `Drop` calls `set_trace_pid(None)`, and hold one for the loop body.
  Cosmetic at v0.5 (the only `trace_dispatch` callers ARE inside the
  dispatch loop); becomes a real bug if/when traces fire outside it.

- **External fun → BIF mis-routes through the user-module body.** A
  `make_fun(erlang, +, 2)` invoked via `erlang:apply/2` (or any
  closure with `fun_label == u32::MAX` whose target is a registered
  BIF) currently looks up `module_table` and dispatches into the
  auto-loaded `.beam` body. For BIFs that body is
  `erlang:nif_error(undef)` (the stub OTP compiles for C-BIF
  declarations). The fast-path **BIF table lookup** that the regular
  CallExt arm does ahead of user-module dispatch is missing from the
  external-fun path in both the `apply_fun_inner` external-fun arm
  and `prepare_apply2_dispatch`'s external-fun arm. Latent (no
  Phase 3 surface has hit this yet -- closures-to-BIFs are common in
  `lists:map(fun erlang:atom_to_list/1, Atoms)`-style code that DREAM
  hasn't reached) but the fix is mechanical: add a `bif_table.lookup`
  pass before the module-table lookup in both sites, matching the
  Phase 0 BEAM-faithful BIF priority (task #71). The same logic is
  already present in the regular `CallExt` / `CallExtOnly` arms;
  consolidating into a shared "resolve a closure target" helper would
  also fix iter-32's apply/2 module-swap divergence as a class.

  **Suspected relation to iter-38 wedge:** the iter-3 strip_path
  crash lands at `erlang.beam:989` (FuncInfo of fun_info_mfa/1).
  The synthetic top frame names `erlang:fun_info_mfa(<charlist>)`,
  suggesting *something* invoked fun_info_mfa with a charlist arg.
  An external fun targeting fun_info_mfa/1 via apply_fun would
  route through the user-module body (per this latent bug) and
  could surface this shape via a different control-flow path than
  any direct CallExt. Worth pulling forward as iter 39 -- the fix
  is mechanical, and even if it doesn't resolve the wedge, it
  closes a Phase 0 BEAM-faithfulness gap on the path to Phoenix.

- **`prepare_apply2_dispatch` allocates owned strings on every call**
  for `closure_mod_name` / `closure_fun_name` (used only by
  `trace_dispatch`). With trace disabled, the allocations are dead
  work. A `Cow<'_, str>` or a lazy formatter would skip the copy on
  the cold path. Perf micro-opt; defer until profiling shows it
  matters.

- **Iter-30's refresh does `Arc::clone(ctx.module_table)` on every
  dispatch entry.** O(1) (atomic increment) but it does fire per slot
  on a hot path. If the slot count dominates over a long-running
  daemon (~10^9 slots), the atomic ops could be measurable. Defer
  until a profile points at it; the correctness alternative (only
  refresh on first-touch) has the iter-30 staleness bug, so any
  optimisation has to preserve the invariant.

- **The phase3 probe is `#[ignore]`-d.** preflight runs the regression
  nets added in iter 36 (boot_executor `{error,_}` surfacing,
  cross-module-closure-after-autoload) which catch the two
  highest-cost iter-30 / iter-29-class regressions, BUT the probe
  itself only runs when an operator passes `--ignored --nocapture`.
  When kernel boot eventually goes green (Phase 3 close-out), the
  probe should flip from `#[ignore]` to a regular preflight test --
  if a regression breaks kernel boot, preflight should catch it.
  Pinned by the comment at the top of `phase3_otp_boot.rs`: "When the
  last iteration lands the assertion goes green; the `#[ignore]`
  attribute is removed in the same commit and the test joins the
  regular gate."

### Phase 4 readiness items

Phase 4 opens when Phase 3 closes (probe reports kernel `running`).
Known surfaces to watch for:

- **`logger:macro_log` short-circuits the OTP handler chain** (see
  *Known bugs (latent)* below for the full discussion + fix
  options). This is the FIRST landmine Phase 4 hits, because the
  `:logger` application's `:logger_std_h` install is one of
  Elixir's first boot steps. Plan for this -- the fix is not
  drop-in.
- **Elixir's BIF surface is denser than OTP's.** The
  `cargo xtask bif-gap-sweep` snapshot identifies ~163 missing
  `erlang:*` MFAs across 1310 OTP modules; Elixir adds its own
  Erlang-wrapper layer on top. Expect a batch of numeric +
  binary/atom-conversion BIFs to surface early (`abs/1`, `floor/1`,
  `ceil/1`, `binary_to_list/{1,3}`, `atom_to_binary/{1,2}`,
  `binary_to_integer/{1,2}`). The bif-gap-sweep process note above
  describes how to batch them rather than land one per iter.
- **`:elixir` application start invokes `:code.ensure_loaded` for
  a swath of modules at once.** Currently each autoload is
  individually serviced; profile the boot time once we get there
  and decide whether bulk-load fast-path is needed (probably not
  for v0.5; it is a Z4-perf-tail item).

### Phase 6 / 7 readiness items

Pre-tag work that does NOT block the empirical loop but DOES block
the tag once Phases 3-5 close.

- **Cold-start benchmark harness for Z4 perf.** Z4 gates the tag
  on `<100ms cold start` (per the v0.5 success criteria in
  `docs/design/02-roadmap.md`). No harness exists yet to measure
  it: the `dreamvm-acceptance` cluster test measures cluster
  formation, not single-node cold start. Need a small harness
  (in `crates/dreamvm-acceptance` or sibling) that spawns one
  `dreamvm-cli daemon`, times until the HTTPS endpoint accepts a
  connection, and reports the duration. **Trigger:** Phase 5
  closes and Phase 7 opens. **Anti-pattern to avoid:** measuring
  `cargo run` instead of the release binary -- the cold-start bar
  is for the release artifact only.
- **Z4 perf workload definition for the `<=1.5x C BEAM` half.**
  Per `~/projects/dreamvm-docs/roadmap/discussion.md`, the perf
  bar is `Phoenix-stack workload <= 1.5x C BEAM`. The exact
  workload needs naming: the LiveView acceptance app's counter
  + PubSub broadcast is one candidate; a synthetic
  `n_clients * m_messages` benchmark is another. Decide before
  Z4 opens so the comparison is reproducible.
- **G2 smoke-persona scripts.** The smoke-test discipline
  (`docs/process/smoke-test-discipline.md`) is methodology; G2
  needs the actual persona prompts and the doc surfaces to walk.
  Personas the v0.5 close-out should cover: Phoenix dev adopting
  DREAM, embedded operator deploying a daemon, evaluator reading
  the docs cold. Land the prompts before Z5 readiness walks open
  so each persona is tested against a stable target.

### Phase 3 iter 11 root cause (closed)

The iter-11 kernel-boot blocker turned out to be **two distinct bugs**
combined, both now fixed:

1. **catch-stack double-pop (the real one).** `raise_exception` popped
   the catch frame when routing to a handler, *and* the handler's
   `TryCase` opcode popped it again. This silently removed the *outer*
   catch frame whenever an inner catch re-raised due to a class
   mismatch -- which is exactly the kernel boot's shape
   (`logger:internal_init_logger`'s `catch throw:R` running on an
   error-class case_clause: the inner catch's re-raise lost
   `master_init`'s outer frame). OTP's `beam_common.c::handle_error`
   does NOT decrement `c_p->catches`; only `try_case` does. DREAM now
   mirrors via `.last().cloned()` in `raise_exception`.
   Reproduction at `crates/dreamvm/tests/cross_module_try_apply.rs`
   (`*_nested_throw_only` cases).

2. **`logger_formatter:check_config/1` undef.** The downstream symptom
   that triggered the case_clause in the first place. Native BIF stub
   returning `ok` (DREAM's tracing-bridge backend bypasses the OTP
   formatter pipeline, so config validation is a no-op for us).

3. **`apply/3` no-proc_ctx fallback regression** (caught by writing
   the iter-11 reproduction). Iter 6 introduced an autoload check that
   only consulted `proc_ctx.module_table`; Vm::call / fun-body
   dispatch (which run without a proc_ctx) saw target_module_present
   = false and raised a phantom undef instead of dispatching. Fixed
   by mirroring CallExt's two-source lookup (`process.module_table`
   as the fallback).

The probe still fails after these three landings -- a different
surface (probably `os:internal_init_cmd_shell/0` or further BIF gaps
inside `init_kernel_handlers`). The catch-stack work doesn't close
iter 11; it unblocks it. Subsequent iterations name the next gap.

### Architecture follow-ups (carried from plan.md *Recent discoveries*)

- **`dispatch_loop` is at LLVM's compilation-size ceiling -- any
  meaningful addition trips a debug-build stack overflow.** This
  was originally framed as a v0.6 architecture pass; that framing
  was wrong. The ceiling is a *Phase 3 enabler*: it actively
  blocked the iter-38 `Return`-opcode diagnostic eprintln and the
  iter-39 external-fun -> BIF priority fix in
  `prepare_apply2_dispatch`, and iter 42's bare-badarg surface
  (the `init:run_on_load_handlers/0` worker raises between
  IP 4408 and IP 4415 -- inside `Allocate` / `InitYregs` /
  `RecvMarkerReserve`, BEFORE the monitor BIF that CallExt would
  trace) is going to need per-opcode instrumentation that can't
  be hung off the existing trace helpers. Has been scheduled as
  iter 42 (see plan.md *Now*).

  **Symptom**: adding code to or under `dispatch_loop` causes the
  *unittest binary's* test-runner harness thread to overflow its
  stack *after* all 176 named tests pass green. The dispatch
  loop body is a 10k+ line `match` inside one function; LLVM in
  debug mode produces a frame that, combined with compiler-
  allocated scratch space for the giant match, overflows the
  harness thread. `RUST_MIN_STACK=16777216` does not help (the
  overflow is on the harness thread, not the spawned-test
  thread).

  **Target shape: full Dispatcher<P> extraction.** The existing
  `// Dispatcher<P>` comment at lib.rs:3978 already names the
  destination -- iter 42 lands it. Best-design framing, not
  least-work: the half-step (split the giant match into per-
  family sub-matches with locals still closing weirdly over the
  loop body) would lift the LLVM ceiling but leave the code in
  a transitional shape that future iters would have to undo and
  redo. Cleaner to land the final architecture in one pass --
  the work to touch every opcode arm is the same either way,
  the type system protects the move, and ending up in the right
  place avoids paying the same migration cost twice.

  Shape:
  1. `Dispatcher<'a, P>` struct owns the per-slot execution
     state references: `&'a mut ProcessImpl<P>`,
     `cur_module: Arc<DreamModule>`,
     `bif_table: &'a BifTable`,
     `proc_ctx: Option<&'a mut ProcessBifCtx<'a>>`,
     and any thread-local-like state currently held as
     locals (the dispatch trace pid, the lazy `process.module` /
     `process.bif_table` / `process.module_table` populate flags).
     Generic over the `SchedulingPolicy P` so the existing
     `LatencyPolicy` / `CooperativePolicy` / `OsThreadPolicy`
     specialisation keeps its `#[inline]` story.
  2. Body-local macros become methods returning a strongly-typed
     `DispatchStep` enum:
       - `Continue` -- next iteration of the trampoline
       - `Yield { resume_ip }` -- reduction-boundary yield
         (carrying the iter-39 `dispatch_module` save)
       - `Waiting { resume_ip }` -- receive park
       - `Trapped { resume_ip }` -- async-BIF trap
       - `Exception(Exception)` -- exception propagation
       - `ModuleNotLoaded { module, resume_ip }` -- autoload
         signal
       - `Hibernate { ... }`, `NodeTerminated { ... }`, etc.
     `raise_exc!` becomes `self.raise(exc)`; `tail_return!`
     becomes `self.tail_return()`; `signal_autoload!` becomes
     `self.signal_autoload(...)`. Each returns a `DispatchStep`
     and the trampoline propagates it. The current
     `Result<Term, InterpError>` shape of the body stays, just
     wraps Step at the boundary.
  3. Each opcode (or natural family where a family handler is
     cleaner than per-opcode methods) becomes a method on
     `Dispatcher<P>`. Granularity should follow what the type
     signature naturally wants -- guards that share an operand-
     resolve pattern can share a method; the CallExt /
     CallExtOnly family stays one method (it's already a single
     conceptual dispatcher per opcode form).
  4. `fn dispatch_loop` becomes the trampoline: construct
     `Dispatcher`, loop on instruction fetch + reduction
     accounting + step propagation. The trampoline body shrinks
     to a few dozen lines.

  Concrete DoD assertions (ceiling-relief tests):
  - **All 176 existing `dreamvm-interp` lib tests pass.**
  - **`just preflight` green.**
  - **Re-add the iter-38 `Return`-opcode `DREAMVM_TRACE_RETURN=1`
    env-gated trace** -- the change that previously tripped the
    ceiling. Must compile + test green.
  - **Re-add the iter-39 `prepare_apply2_dispatch` external-fun
    -> BIF priority branch** -- the other change that tripped
    the ceiling. Same.
  - **`dreamvm-bif-erlang::prepare_apply2_dispatch::Apply2Setup`
    enum variant `BifResult`** is wired through both CallExt and
    CallExtOnly apply/2 intercept arms (the iter-39 draft).
  - **The phase3 probe stays at exactly the iter-41 surface
    (bare badarg in on_load worker).** No iter-43 work in this
    extraction commit -- it is structural only. iter 43 picks
    up the on_load badarg root cause WITH per-opcode
    instrumentation that the extraction enables.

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

- **`logger:macro_log/{3,4,5}` BIF short-circuits before the OTP
  handler chain.** `logger_server:do_internal_log` ends with
  `spawn(logger, macro_log, [Location, Level | Data] ++ [Meta])`;
  in OTP the spawned process runs `macro_log` -> `log_allowed/4` ->
  `do_log_allowed/5` -> `logger_backend:log_allowed/3`, which walks
  the configured handler list and invokes each handler's `log/2`
  callback. DREAM's `bif_logger_macro_log_*` BIFs win precedence
  over the user-module body (Phase 0 BEAM-faithful BIF priority,
  task #71); they emit to DREAM's `backend::emit` (which feeds the
  tracing-bridge backend + the ring) and `return ok`. The
  configured OTP handler chain never runs. This was invisible at
  iter 12 (DREAM's tracing-bridge backend caught the events; the
  configured handler at that point is `logger_simple_h` which has
  already been "primed" before the kernel sup starts), but the
  moment user code installs a real handler (Phoenix's
  `LoggerJSON.Formatters.Basic`, an Elixir `:logger_std_h`, etc.)
  the handler's `log/2` callback will silently never fire. Trigger:
  Phase 5 / Phoenix boot installs a handler and a downstream log
  call goes through the `?LOG_INTERNAL` -> `do_internal_log` ->
  `spawn(logger, macro_log, ...)` path. Fix options: (a) remove the
  BIFs and let the user-module `macro_log/4` body run (loses the
  fast-path emit to DREAM's backend; need a backend shim at
  `logger_backend:log_allowed/3` instead), (b) make the BIF fall
  through to the user-module body when DREAM detects a handler
  beyond the simple bridge is installed, (c) replicate the
  filter/handler chain inside `do_log` so DREAM's BIF is
  observably equivalent. (c) is the most BEAM-compat-correct but
  duplicates OTP code; (a) is the cleanest if the perf cost is
  acceptable.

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

- **`prim_file.beam` from OTP 28 cannot be IR-lowered** because of the
  `nif_start` opcode (a no-op marker for NIF stubs). DREAM does not
  load NIFs and `prim_file:*` is implemented as native BIFs, so the
  module body never runs anyway -- this is a regression net rather
  than a boot blocker. `peer.beam` and `erlang.beam` are no longer
  affected: `bs_get_binary2` + `bs_init_writable` landed in iter 17b
  and `bs_skip_bits2` landed in iter 20. **Trigger to fix:** any
  module on the boot critical path that emits `nif_start` and whose
  body DREAM needs to execute. The lowering arm is trivial (a no-op
  opcode); the work is mostly the IR variant + dispatch arm
  scaffolding. Pinned by the smoke test at
  `crates/dreamvm/tests/phase3_otp_module_loadability.rs` (the
  `KnownGap("nif_start")` entry).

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
