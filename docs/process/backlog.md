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
  stdlib), and queue them together. **June 2026 sweep run (this
  session):** 138 erlang:* MFAs missing across 1309 OTP modules.
  Top-cliff batch landed: `list_to_binary/1` (121 callers),
  `binary_to_list/1` (116 callers), `iolist_size/1` (45 callers),
  `is_process_alive/1` (21 callers). The remaining tail is either
  dispatch-level intercepts the sweep doesn't see (`apply/{2,3}`,
  `module_loaded/1`, pdict ops -- false positives) or deferred work
  (port BIFs, distribution control, hibernate). **Anti-pattern to
  avoid:** Adding BIFs from the sweep without a known consumer --
  the sweep is a forward indicator, not a backlog. Use it to
  prioritise what's likely to land next, not to pre-emptively
  implement everything. **Next likely batch (queued, not yet
  landed):** `erlang:float_to_binary/{1,2}` (8 OTP callers
  including the `:json` encoder Phoenix uses for LiveView assigns
  + `io_lib`), `erlang:float_to_list/{1,2}` (13 callers including
  `cerl` / `core_pp` -- non-runtime), `erlang:list_to_float/1`
  (10 callers including `calendar` / `crashdump_viewer`),
  `erlang:binary_to_integer/1` (11 callers). The float-to-string
  family is the most pressing because Elixir.Float:to_string/{1,2}
  delegates to `:erlang.float_to_binary` (a real consumer the
  moment Phase 6+ renders a LiveView assign containing a float --
  see the dedicated Elixir.Float.to_string entry in *Phase 5
  post-mortem*). The /1 form's default-`[:short]` shape needs the
  Grisu3-style shortest-roundtrip impl; OTP's
  `erts/emulator/sys/common/erl_printf_format.c::sys_double_to_str`
  is the reference.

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

- **DONE (post-Phase-3 hardening commit `3d44613`)** --
  `set_trace_pid` guard. `TracePidGuard` in `dispatch_trace.rs`
  save/restores the prior pid on drop; `Dispatcher` holds one as
  a field so the outermost drop clears the thread-local. Nested
  `apply_fun` re-entries save-and-restore correctly.

- **External fun → BIF mis-routes** -- BOTH sites now fixed.
  `prepare_apply2_dispatch` got the `Apply2Setup::BifResult` branch
  in iter 42 Stage 3 (`b59945c`); `apply_fun_inner`'s external-fun
  arm already had the `bif_table.lookup` ahead of module-table
  dispatch (lib.rs:3572-3574). Consolidating the two into a shared
  "resolve a closure target" helper is still a worthwhile cleanup
  -- there's duplicate logic in three places now (regular CallExt,
  prepare_apply2_dispatch, apply_fun_inner) -- but no longer a
  latent BEAM-compat bug. Pull when next iter touches closure
  resolution. **Autoload audit confirmed (this session):** all
  external-fun paths in `op_call_fun`/`op_call_fun2` (iter 51) +
  `apply_fun_inner` (iter 54) + `prepare_apply2_dispatch` (iter 54)
  try autoload via `Apply2Setup::AutoloadNeeded` before declaring
  badfun. The remaining badfun_no_interner sites (non-Fun input;
  invalid-label after module loaded) cannot autoload by construction.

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

- **DONE** -- phase3 probe runs on the regular preflight gate; the
  `#[ignore]` attribute dropped when kernel boot went green. The
  docstring at the top of `phase3_otp_boot.rs` describes the closed
  state.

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
  `binary_to_integer/{1,2}`). (Iter 44 landed the numeric trio
  `abs/1` / `ceil/1` / `floor/1`; the bif-gap-sweep is the right
  next-tool when Phase 4 surfaces another batch.)
- **`:elixir` application start invokes `:code.ensure_loaded` for
  a swath of modules at once.** Currently each autoload is
  individually serviced; profile the boot time once we get there
  and decide whether bulk-load fast-path is needed (probably not
  for v0.5; it is a Z4-perf-tail item).
- **`user_drv.beam` cannot be IR-lowered** (opcode 139 `bs_skip_utf8`).
  Phase 3 sidestepped by adding `{nouser, []}` to the synthesised
  `init:get_arguments/0` answer in iter 46, so `user_sup` chose
  the no-tty boot path. `prim_tty.beam` now lowers (the `nif_start`
  arm landed). Elixir's `IO` surface may want a real user driver;
  Phoenix probably doesn't until the CLI tools layer (`mix release`
  etc.). Pinned by
  `crates/dreamvm/tests/phase3_otp_module_loadability.rs`.
- **iter-46 stubs that lie if anyone reads back.** Captured here
  so the next iter that surfaces a re-read knows to fix-not-stub:
  - `rand:seed/2` returns `ok` (real return is a `state()` tuple);
    `rand:uniform/1` always returns `1`. global:init's
    `_ = rand:seed(...)` and the `CreX` derivation work because
    the boot path doesn't pattern-match the result or require
    distinct random values. Any Phase 4+ consumer that needs
    actual randomness (load-distribution, jittered timeouts,
    random keys) will silently get the same answer every call --
    surface, then implement the real `rand` BIFs (rand.beam
    can't be lowered: opcode 118 `bs_get_float2`).
  - **DONE (iter 57)** -- `process_flag/2` for `async_dist` /
    `sensitive` reads back the value it just set
    (`ProcessFlags.async_dist` / `.sensitive`). Same pattern as
    monitor_nodes; the flag has no functional effect yet, just
    honest round-trip.
  - **DONE (iter 57)** -- `process_flag(monitor_nodes, Bool)`
    uses the real per-process subscription counter
    (`ProcessFlags.monitor_nodes_count`). Increments on `true`,
    decrements on `false`, returns the prior count.
  - **DONE** -- `erlang:system_flag/2` `system_logger` stores
    per-VM in a OnceLock<Mutex<Term>> cell and returns the prior
    pid / atom (atom `undefined` on first call). See
    `dreamvm-bif-erlang::stdlib::bif_system_flag_2`.
  - `nodes/2`'s InfoMap is always `#{}` -- the requested keys
    (`connection_id`, `node_type`, `nodedown_reason`) are
    deliberately not populated. Surface a consumer that
    pattern-matches the map and implement the key set then.
  - `io:setopts/{1,2}` (iter 49) always returns `ok` without
    storing the option list. `io:getopts/1` (not yet
    implemented) will need to return what was set, not the
    default. Root cause: DREAM has no `standard_io` io_server at
    v0.5 -- the placeholder group leader never replies to
    `{io_request, From, Mref, Req}`, so without the BIF
    intercept the user-module path hangs forever. **Real fix:**
    a `dreamvm_standard_io` BEAM (or Rust) process registered as
    the default group leader, with a receive loop that handles
    `{io_request, From, Mref, Req}` for `{put_chars, ...}`,
    `{setopts, _}`, `{getopts}`, and `{requests, _}`. Stores
    per-server opts so the round-trip is honest. Trigger: a
    Phase 5 consumer that depends on `io:get_chars` /
    `io:get_line` returning binaries vs latin1 lists (the
    primary setopts effect), or that pattern-matches
    `io:getopts/1` against a non-default value.

### io-server architecture (v0.5 substrate, queued)

The Phase 4 / Phase 5 boot path drives multiple `io.erl` calls into
`standard_io`. Today (iter 49) `io:setopts/{1,2}` is intercepted at
the BIF level because the placeholder group leader has no receive
loop. The structural fix is a real `dreamvm_standard_io` process
implementing the OTP io-server protocol (`{io_request, From, Mref,
Req}` -> `{io_reply, Mref, Reply}`). Once it lands, the
`io:setopts/{1,2}` BIF intercepts can be removed and `io:put_chars`,
`io:get_chars`, `io:nl`, etc. all work through the same gate
without per-function BIF intercepts. Forcing function: the next
Phase 4 / 5 iter that surfaces an `io.erl` function with a
behaviour the BIF cannot fake.

### math:* BIF surface (v0.5 Phase 5 substrate gap)

**DONE.** Landed in commit `abbecde` + review-fix `524191a`. New
`crates/dreamvm-bif-erlang/src/math_mod.rs` registers 22 of the 23 BIFs
natively (sin/cos/tan, asin/acos/atan, atan2/2, sinh/cosh/tanh,
asinh/acosh/atanh, exp/log/log2/log10, pow/2, sqrt, ceil/floor,
fmod/2). `pi/0` and `tau/0` stay un-intercepted (loaded math.beam
runs them as constant returns). `erf/1` and `erfc/1` deliberately
NOT registered -- A&S 7.1.26 has 1.5e-7 max error but collapses to
0.0 in the erfc tail; silently-wrong is worse than no answer.
Calls fall through to `math.beam` body's `nif_error(undef)` ->
`error:undef`, which is BEAM-compat correct. Re-land with
Chebyshev-rational impl (Cody 1969 / NR erfcc style) when a real
consumer surfaces. The Elixir.Float ceil/floor/round intercepts were
dropped in the same chunk -- Elixir.Float.beam now lowers (bs_get_float2
is the iter-8 sibling) and its real body delegates to math:* for the
integer-precision arms. Closes the round/2 precision divergence
(Elixir's bit-level mantissa decomposition wins, not Rust's
multiply-then-round) and one instance of the
"intercept-shadows-real-code" design debt. **BigInt overflow** path
matches OTP: BigInts of magnitude > ~2^1023 raise `badarith` before
the math function runs, mirroring OTP's `big_to_double` returning
`-1` (caught by fresh-eyes review; original chunk silently returned
finite values for `math:tanh(2^2000)` etc.).

### Post iters 47-52 issues queue (Phase 4 buildout)

Items surfaced during the iter 47-52 buildout. Phase 4 closed at iter
53 (the probe is green on the regular gate); the Logger.Formatter
divergence was resolved as part of that close-out.

- **DONE (iter 54)** -- `unwrap_regex` no longer clones the inner
  `Regex` per call. The closure form `with_regex(term, f)` in
  `dreamvm-bif-erlang::re` borrows the `Regex` for the closure's
  duration via `Any::downcast_ref` without recovering the `Arc`. Hot
  path (a `Logger.Formatter`-style pre-compiled MP invoked per log
  call) pays only the downcast cost now.

- **`op_call_fun` and `op_call_fun2` have nearly-duplicate
  external-fun + autoload arms (iter 51).** Both methods do the same
  three-step dance: try the bif_table, try the process_bif_table, try
  the user module via module_table, fall through to autoload-or-badfun.
  Extracting a `dispatch_external_fun` helper that returns
  `Result<DispatchStep, InterpError>` would collapse ~100 lines of
  duplicated logic. Defer to the next iter that touches CallFun for a
  real reason.

- **DONE -- wrong-type-BIF spawn-loop sweep.** The specific instance
  (`process_flag(monitor_nodes, _) -> integer`) closed in iter 49;
  iter 57 added real per-process storage for `async_dist` /
  `sensitive` so those round-trip honestly; `system_flag(system_logger)`
  has per-VM storage. The BootExecutor's watchdog (cap 1000 live
  processes) bounds any remaining wrong-type instance to a fast-fail
  before the host OOMs. Remaining watchlist items that COULD still
  surface a spawn loop in the future: `erlang:nodes/{0,1,2}` returns
  `[]` and `nodes/2`'s InfoMap is `#{}` -- if a caller does
  `case erlang:nodes() of [N|_] -> ... end` in a supervised init,
  same shape. Mitigated by watchdog; fix when a real consumer
  surfaces.

- **The "stubs that lie" pattern keeps growing.** Iters 46/49 added
  entries to *Known bugs (latent)*'s stub list. The architectural
  alternatives -- real io_server, real subscription counter, real
  rand state -- are each substrate-level chunks that get deferred
  every iter. Forcing function for a sweep: a Phase 5 surface where
  one of the lying stubs is materially observable. Until then the
  backlog entries are the trail-of-breadcrumbs for a cold pickup.

- **op_call_fun's autoload-on-miss must also handle the
  `non-user-fun + tail-call` case.** Iter 51 added autoload to
  `op_call_fun` / `op_call_fun2` / `apply_fun_inner`. There may be
  *other* paths that resolve an external fun without trying
  autoload: `apply/2` intercepts, the closure-tail-call sites in
  CallExtOnly arms, `make_fun/3`-built funs invoked via apply. Audit
  by grepping for `badfun_no_interner` and verifying each site can
  reach autoload before declaring badfun.

- **DONE** -- all iter 47-52 BIFs have crate-local unit tests:
  unicode:characters_to_list/{1,2} (unicode.rs:300-365), erts_internal:
  list_to_integer/2 + erlang:binary_part/{2,3} (stdlib.rs:2522-2615),
  erlang:error/3 (exc.rs:155-177), re:* (re.rs:579-647), prim_tty:
  isatty/1 (io_format.rs trailing tests).

- **DONE (iter 56)** -- opcode-name divergence sweep. Scanned all 1803
  `.beam` files under the pinned OTP + Elixir installs. The only real
  missing opcodes are `nif_start` (14 modules, already a documented
  KnownGap for `prim_file` / `prim_tty` / etc.) and `set_tuple_element`
  (4 modules: `zip`, `elixir_erl`, `Mix.Compilers.{Elixir,Test}` --
  dev/compile-time tools, NOT on the Phoenix runtime boot path). All
  other "missing" matches in the initial grep turned out to be
  meta-instruction families (`test`, `bif`, `gc_bif`) which
  `beam_disasm` reports for sub-dispatched test/bif calls, not real
  opcode names. The sweep script is at /tmp/sweep.erl (recreate from
  this commit's diff if needed).
- **DONE (subsumed by iter 56 sweep)** -- the broader opcode-name
  divergence sweep covered the same surface as the `is_bitstr`
  follow-up. Only `nif_start` and `set_tuple_element` surfaced as
  missing; `nif_start` is now lowered and `set_tuple_element` is
  dev/compile-time tools off the runtime path.

- **DONE -- `gc_bif3` arity debug_assert.** The
  `debug_assert!(bif_table.entry_view(*bif).map(|v| v.arity) ==
  Some(3))` is in place in `op_gc_bif3` (verified this session at
  lib.rs:7486); parity with gc_bif1/gc_bif2 is maintained.

- **Phase 5 trajectory: substrate-vs-stub.** Each Phase 4 iter
  alternated between *real primitive* (re, binary_part, gc_bif3) and
  *band-aid stub* (io:setopts, process_flag(monitor_nodes), nodes/0
  returning []). Phase 5 (Phoenix) will surface many more such
  decisions: bandit's transport setup, Plug's middleware chain,
  Phoenix.PubSub's process registry. Pre-Phase-5 architectural pass
  worth considering: **what is the actual minimal substrate Phoenix
  needs that DREAM doesn't have, vs what can stay band-aided?** A
  one-iter inventory pass before opening Phase 5 saves rework when
  the surface explodes.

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

### Phase 5 post-mortem (band-aids landed, structural gaps surfaced)

Phase 5 closed at iter 8 with the boot probe green, but several
iters were band-aids over substrate gaps that may surface as real
correctness issues during Phase 6 (G1b live-endpoint assertions).
Cataloguing them here so a Phase 6 surface that misbehaves can be
cross-referenced against the band-aid that papered over it.

- **`telemetry:{attach,attach_many,detach,execute/2,execute/3,
  list_handlers}` are no-op intercepts** (iter 6,
  `crates/dreamvm-bif-erlang/src/telemetry.rs`). The handler chain
  is silently empty. Any G1b assertion that depends on telemetry
  events firing (Phoenix's request-logging handler, channel join
  / disconnect metrics, bandit's connection counters) will silently
  see no events. Same observation shape as the `logger:macro_log`
  short-circuit. **Real fix:** either an `apply_fun` park substrate
  (the cross-cutting fix), or a Rust-side replay of the OTP handler-
  chain inside the BIF so DREAM observably calls each registered
  handler. **Trigger:** a G1b that asserts on an event count
  reported through telemetry.

- **`Elixir.Float.to_string/{1,2}` calls missing `:erlang.float_to_binary/{1,2}`.**
  With the math:* substrate landing this session, the
  Elixir.Float.beam body wins precedence and most arms (ceil/floor/
  round/pow/parse/ratio) work. But `to_string/1` calls
  `:erlang.float_to_binary(F, [:short])` and `to_string/2` calls the
  /2 form with an expanded option list (`[{:decimals, N}]` /
  `[{:scientific, N}]` / `:compact`); neither erlang BIF is in
  DREAM's registry. Phase 5 probe didn't surface this because the
  boot path doesn't render floats to strings; a Phase 6+ surface
  that renders LiveView assigns containing floats, or logs a float
  via `Logger.info/1`, would undef on Elixir.Float:to_string. Real
  fix: native `erlang:float_to_binary/{1,2}` honouring the
  `[:short]` / `[{:decimals, N}]` / `[{:scientific, N}]` /
  `:compact` option shape (the `:short` form is the OTP 25+
  Grisu3-equivalent shortest-roundtrip form). Trigger: a Phase 6+
  consumer renders a float to a string.

- **`Elixir.Float:{ceil,floor,round}/{1,2}` native intercepts** (iter
  6, `elixir_float.rs`). Three specific concerns:
  - `round/1` mirrors `:erlang.round/1` (banker's: half-to-even)
    correctly.
  - `round/2` (precision variant) is **double-wrong** in two ways:
    (a) Rust's `f64::round` is half-away-from-zero, but Elixir's
    `Float.round/2` is `:half_up` (toward positive infinity for
    `.5` cases regardless of sign); (b) DREAM scales by `10^p`
    then rounds, but Elixir does a bit-level decomposition of the
    float's mantissa+exponent specifically to avoid FP error from
    the multiplication. Two-of-two divergences for non-zero
    precision: silent for inputs that don't land on a `.5` boundary
    at the target digit, observable for the ones that do
    (`Float.round(0.125, 2)` returns `0.13` in Elixir, `0.12` in
    DREAM today). The Phoenix.PubSub partition-count site uses
    `Float.ceil/1` (not round/2) so the boot path is unaffected;
    a real fix needs the bit-level impl mirroring Elixir's source
    `lib/elixir/lib/float.ex::round/3`.
  - `parse/1` and `to_string/{1,2}` are NOT intercepted; if a G1b
    code path hits them, the autoload of Elixir.Float will fail
    (same bs_get_float2 KnownGap as `Elixir.Regex` / `rand`). Add
    native intercepts as they surface, or lower bs_get_float2 (the
    sibling of iter 8's bs_get_integer2).

- **`re:import/1` returns a never-matching `mp()`** (iter 7,
  `re.rs`). Elixir regex literals compiled with OTP 27 embed as
  `{re_exported_pattern, _, _, _, SerializedBlob}` and
  `Elixir.Regex.safe_run/3`'s `else` branch invokes `:re.import/1`
  to re-compile. DREAM has no PCRE-blob decoder; the intercept
  returns a `\b\B` (impossible by construction) regex, so all such
  imports observably `nomatch` on every subject. Phoenix's host
  check `host =~ ~r"[^:]:\d"` is wrapped in `if =~`, so the warning
  branch silently never fires; that's the correct *observable*
  behaviour for our specific host of "localhost" but is silently
  wrong when the imported regex is meant to MATCH something. **Real
  fix:** decode the OTP-27 exported blob (requires PCRE knowledge)
  OR teach `Elixir.Regex` to re-compile from `source` even on the
  exported-pattern path (probably easier; requires a runtime patch
  to safe_run / a small DREAM-side intercept). **Trigger:** a G1b
  that uses a regex literal compiled with Elixir 1.19.4 + OTP 27
  for actual matching (LiveView template engine, route matchers).

- **`apply_fun` cannot park on closure-side timeout receive** (root
  cause, surfaced iter 5 / 6). Captured in *Known bugs (latent)*
  with the trap+resume v0.6+ design sketch. Every Phase 6 surface
  where a closure-from-HO-BIF needs to gen_server:call will need
  another no-op band-aid (like the telemetry intercepts) OR the
  structural fix. Watch for `apply_fun_interp_fault:WaitingForTimeout`
  in the trace.

- **`raise_exception` y_stack NIL-pad on cross-catch shrink** (root
  cause, defensive fix iter 5). Captured in *Known bugs (latent)*
  with the watermark refactor sketch. Handlers that read pre-catch
  Y values on the cross-shrink path silently see NIL. The
  master_init case that surfaced this only reads Y(5) (the catch
  result), so safe. Other handlers in the wild may misbehave.
  Trigger: an exception caught at a handler whose body uses Y(0..N)
  for something other than the catch result, where intermediate
  catches shrunk the stack below the handler's recorded depth.

- **`bs_get_integer2` opcode helper inherits `bs_match`'s
  "Unaligned" deferral** (iter 8). Non-byte-aligned binary inputs
  raise `UnsupportedInstruction` rather than failing the match.
  OTP's bitstring rep handles sub-byte slices natively; DREAM's
  `Repr::Binary` is byte-granular. Pinned by the existing
  "bitstring deferred" comment in `dispatch/binary.rs`. **Real
  fix:** the bit-level binary representation pending elsewhere
  (`docs/crates/dreamvm-term.md` *Deferred*).

- **DONE -- `bs_get_float2` opcode lowering + `erlang:float/1`
  BIF.** Sibling of `bs_get_integer2`: new IR variant
  `Instruction::BsGetFloat2`, lowerer arm, dispatch shim, and
  `BinaryMatchContext::get_float` primitive that handles
  binary16/32/64 with endianness. `BitExtractError::InvalidFloatSize`
  was added for the OTP-mirroring "invalid bit count -> branch
  fail" path. `erlang:float/1` numeric coercion BIF registered
  (was the actual surface blocking Elixir.Float.beam autoload --
  the backlog's prior "bs_get_float2 is the blocker" diagnosis was
  wrong; the bit-syntax claim was outdated and no module in the
  pinned OTP 28.3 / Elixir 1.19.4 actually emits the opcode).
  Net effect: `Elixir.Float.beam`, `Elixir.Regex.beam`, and
  `rand.beam` all lower cleanly now. `rand.beam` pinned green in
  `phase3_otp_module_loadability.rs`. **Follow-up:** drop the iter
  6 `Elixir.Float:{ceil,floor,round}/{1,2}` native intercepts so
  the (correct) loaded Elixir body wins -- the round/2 intercept
  was the double-wrong workaround that surfaced this entry.

- **HO BIF kernel-boot dependency: `maps:fold/3` is the *only*
  load-bearing one.** Bisection (Phase 5 post-Z6 cleanup): emptying
  the `dreamvm-bif-lists` `HO_BIF_REGISTRY` (all 11 lists HO BIFs)
  leaves phase 3 + phase 5 GREEN -- `lists.beam`'s pure-Erlang
  fallbacks are sufficient and run through regular `CallFun` (which
  can park properly). Emptying `dreamvm-bif-maps` `HO_BIF_REGISTRY`
  fails phase 3 ("kernel NOT running") because `maps.beam`'s
  user-module `fold` walks the map via the iterator protocol
  (`erts_internal:map_next/3`) which DREAM has not implemented;
  the kernel boot path (code.erl, logger_*, kernel_refc, global,
  erpc -- many users) hits an exception when `maps:fold/3`
  dispatches to the user-module body and tries the iterator.
  Keeping just `maps:fold/3` registered (other maps HO BIFs
  empty) is sufficient to keep phase 3 + phase 5 GREEN.
  **Implications for v0.6+ trap+resume migration:**
  - Drop the `dreamvm-bif-lists` `HO_BIF_REGISTRY` entirely; the
    11 `lists:*` HO BIFs become user-module dispatch (clean win
    on the park-on-receive issue, no kernel-boot impact).
  - Keep `maps:fold/3` and the other maps HO BIFs intercepted
    until the map iterator protocol lands in `dreamvm-bif-maps`
    + `dreamvm-term`. OR implement trap+resume for `maps:fold/3`
    specifically (the closure-park bug surfaces only when a fold
    closure does a timeout receive; the kernel boot's fold
    closures don't).
  - `ets:foldl/foldr` also use apply_fun but were not exercised
    by the bisection -- audit before disabling.
  Bisection branch is at the working tree (revert to confirm).

- **`apply_fun_inner` runs with `preemptible = false`.** Closure
  bodies cannot honour `should_yield` at the reduction boundary --
  a long-running fun (e.g. `lists:map` over 10k+ items where each
  call does real work) monopolises a slot. Reduction *counting*
  still happens (the fcalls decrement); only the *yield action* is
  suppressed. Acceptable today because the boot path's closures
  are short-lived, but a G1b workload that folds a large list
  through a heavy closure could starve other processes. Same
  v0.6+ trap+resume substrate fixes this.

- **`dispatch_module` stamped on every `Dispatcher::run` Err**
  (iter 5 panic-diagnostic fix). **Audited (Phase 5 post-Z6
  cleanup): safe.** The new stamps fire only on the
  `Err(InterpError::Exception(_))` raise_exception-failed path
  (lib.rs:4402) and the catch-all `Err(e)` (lib.rs:4408). Both
  cases route the process to scheduler death (RegisterOutOfBounds,
  InvalidLabel, raise_exception's `resolve_label` fail) -- no
  subsequent `Dispatcher::new` resume reads the stamped value.
  Recoverable cases (Yielded, Wait*, Trapped, Hibernate,
  ModuleNotLoaded) stamp `dispatch_module` through
  `finalize_step` BEFORE my new code re-stamps, and stamp to the
  same `cur_module` value -- idempotent. `render_process_snapshot`
  reads dispatch_module for a live-process view; the new stamps
  happen at process death so the snapshot post-mortem now reports
  the actually-executing module instead of a stale yield-site.
  Net effect: diagnostic-only.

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

- **`dispatch_loop` LLVM ceiling -- CLOSED by iter 42.** The full
  `Dispatcher<'a, 'ctx, P>` extraction landed in commits
  `e3d3aa2` + `ff8fc50` + `d9c8930` + `93a6f99` + `b59945c`:
  stateful per-slot Dispatcher struct, `DispatchStep` enum, four
  helper methods replacing the body-local macros, 108 `op_*`
  methods (one per Instruction variant) on Dispatcher, slim
  `dispatch_instr` dispatch table (~336 lines of one-liner
  arms), iter-38 `DREAMVM_TRACE_RETURN` + iter-39
  `Apply2Setup::BifResult` BIF-priority fix landed cleanly on
  top. See plan.md *Last completed* for the full narrative.

- **`op_call_ext` and `op_call_ext_only` are each ~1000 lines** with
  12+ intercept families inline (hibernate intercept, pdict pass-
  through, `process_info(self, ...)` shortcut, `apply/{2,3}` intercept,
  `application_controller:*` intercept, `code:*` intercept,
  `erts_internal:*` intercept, scheduler-state `erlang:*` intercept,
  `ets:*` intercept, lists-HO / maps-HO / ets-HO intercepts, and
  the user-module fallback). Iter 42 made per-opcode methods cheap;
  sub-extracting each intercept family into its own helper
  (`intercept_hibernate`, `intercept_apply2`, `intercept_ac`,
  `intercept_code`, ...) would collapse the two giant methods into
  a clean "try-intercept-then-fallback" cascade. Not blocking; pull
  when next iter touches CallExt for a real reason. The pattern is
  already mature -- the intercept helpers exist as free functions
  (`dispatch_application_controller`, `dispatch_code_bif`,
  `dispatch_erts_internal_bif`, etc.); the extraction work is
  threading `&mut self` into each call site rather than passing
  `process / proc_ctx / bif_table` as separate args.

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

- **DONE -- `prim_file:set_cwd/1` body coverage.** Two state-free tests
  added: `prim_file_set_cwd_returns_error_for_nonexistent_dir`
  (covers the io-error -> posix mapping) and
  `prim_file_set_cwd_returns_badarg_for_non_path_input` (tuple input
  via the `extract_path` guard). The successful-call path remains
  covered indirectly by `prim_file_get_cwd_returns_ok_charlist`;
  mutating the cwd in a test would race with parallel execution.

### Phase 7 quality tail (decided; not on the critical path)

These were named in plan.md *Eventually* before the Phase 3 design pass.
They are decided-not-done and sequenced post-headline. Open task IDs in
parentheses match `Task-list reconciliation` in `plan.md`.

- pg churn hardening (#59).
- K1 robustness follow-ups (#62).
- Match-spec `==` loose-equality verify / fix (#64).
- Pdict-through-HO-BIF visibility (#69).
- Async-IO delivery hardening (#35).

### Cross-session observations (design + process)

Surfaced during the post-Phase-5 backlog sweep. Not a single chunk;
each names a structural concern that compounds if ignored.

- **Intercept-shadows-real-code pattern.** DREAM has a growing set of
  BIF intercepts that win Phase-0 precedence over the loaded user-
  module body (Elixir.Float ceil/floor/round/2, telemetry no-ops,
  re:import never-match, logger:macro_log short-circuit, rand:seed/2
  ok-stub). Each was a pragmatic boot-unblock at the time, but the
  pattern is design debt: the intercept replaces the real Elixir/OTP
  algorithm with a less-correct DREAM impl, and removing the
  intercept requires the substrate the real code uses (e.g. math:*
  for Elixir.Float). Net effect today: Phase 5 boot is green ON THE
  BIF intercepts; phase5_phoenix_boot.rs does not exercise the real
  Elixir bodies. **Cleanup discipline going forward:** each new
  intercept should declare its trigger-to-remove in the comment
  (e.g. "remove when math:* lands"); each intercept-removal should
  measure that the boot stays green AFTER removal, not just before.
  See [[math-bif-surface]] for the canonical instance.

- **Backlog grooming cadence is too slow.** The session triage found
  ~12 entries that were already done in prior iters but never closed
  in the doc. Some lived through 8+ iters of intervening work. The
  current rule ("Grooming rides milestone boundaries") under-
  schedules grooming when milestones span many iters. **Suggested
  change:** add a per-chunk grooming step to the loop -- the
  end-of-chunk reflection in loop.md Q1 already asks "what did you
  find broken", but doesn't ask "what backlog entries can you close
  now". One question added in the right place would shrink rot
  meaningfully.

- **Outdated technical diagnoses in backlog.** Two entries this
  session had wrong technical claims (e.g. "Elixir.Float.beam
  blocked by bs_get_float2" -- actual blocker was erlang:float/1; no
  OTP-28 / Elixir-1.19 module emits bs_get_float2 at all). Past
  diagnoses were based on memory rather than measurement. **Best
  practice:** every backlog claim that names a specific opcode /
  BIF / module should be reproducible via a one-liner the entry
  itself cites (the grep / disasm command). Asserts the claim
  against the current pinned OTP, not against past assumption.

- **Phase 6 daemon-boot wiring is not yet a tracked chunk.** Phase 5
  closed the in-process boot probe but did not extend the daemon to
  run the same boot at startup. The G1b ignore reasons were updated
  this session to name this -- but plan.md / backlog.md don't yet
  carry a per-chunk plan for it. **Suggested next step (next
  session):** name the daemon-boot work as the Phase 6.0 chunk
  before the G1b assertions can drop their `#[ignore]` -- it is the
  prereq, not the four endpoint assertions themselves.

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

- **`Term::Repr::Cons` has a recursive auto-derived `Drop`.** A list
  of N elements drops via N nested `Box<(Term, Term)>` drops on the
  Rust stack -- ~50k elements overflows the default 8MB thread
  stack. Surfaced this session while writing the
  `iolist_size_stack_safe_on_long_flat_list` test: 100k passed the
  iterative walker but SIGSEGV'd in the test-cleanup `Drop` path.
  Affects every site that builds or drops a long list:
  `bif_binary_to_list` (just-added; safe at 10k bytes, risky at
  100k+), ETS table cleanup, mailbox drain, `lists:seq/2` results,
  any tight build loop. Real fix: a manual `Drop` impl on `Repr`
  (or a newtype wrapper) that walks the cons spine iteratively and
  drops cells in-place. The same pattern would apply to `Repr::Map`
  pairs and `Repr::Tuple` element vectors if those grow deeply
  nested, but those are bounded by their `Vec` so the immediate
  concern is `Cons`. Trigger: a Phase 6+ workload that builds long
  ETS keys / mailbox queues / iolists and observes a crash. Until
  then the tests cap inputs at 10k to stay below the overflow
  threshold.

- **`apply_fun` cannot park on closure-side receive (Phase 5+
  substrate gap).** HO BIFs that take a fun argument
  (`lists:foldl/foldr/map/foreach/...`, `maps:fold/map/filter/...`,
  `ets:foldl/foldr`) invoke the user fun via
  `BifProcess::apply_fun` which runs a recursive `dispatch_loop` on
  the Rust stack. When the closure body parks on a receive (a
  `gen_server:call` with a finite timeout is the canonical case),
  the inner loop returns `InterpError::WaitingForTimeout` /
  `WaitingForMessage` and `apply_fun_inner` converts it to an
  `error:apply_fun_interp_fault:...` since the Rust stack cannot
  yield to the scheduler. Phase 5 iter 6 worked around the immediate
  surface (`Phoenix.Logger.install/0`'s `for/maps:fold` over
  `:telemetry.attach`) with native no-op `telemetry:*` intercepts
  plus `Elixir.Float:*` intercepts; the underlying gap persists.
  **Real fix (v0.6+):** trap-and-resume around `apply_fun`. When
  the inner loop returns `Wait*`, the HO BIF body saves its
  iteration state to the process (current acc + remaining list/
  iter), returns a typed Trap up through the dispatch_loop, and the
  scheduler parks the process. On wake, the dispatch_loop re-
  invokes the HO BIF with the saved state, which resumes iteration
  from where it left off. Disabling HO BIFs and falling through to
  user-module impls (`lists.beam` / `maps.beam` -- they exist in
  pure Erlang) is NOT a viable substitute: tried at Phase 5 iter 5
  draft and broke kernel boot, because the kernel's own startup
  uses HO BIFs through paths the user-module fallback can't
  satisfy. Each future Phase 5 surface that trips this needs either
  another no-op band-aid (like iter-6 telemetry) or the structural
  fix.
- **`raise_exception` y_stack restore is data-lossy across an
  inner-catch shrink.** OTP's E-pointer model preserves Y-slot
  contents above the live E (they sit in the buffer; reclaim is
  not deletion). DREAM's `Vec<Term>` y_stack truncates on inner-
  catch unwind / `deallocate`, so when the inner catch's handler
  shrinks below an outer catch's recorded depth and then re-raises,
  the outer catch's pre-shrink slot contents are physically gone.
  Iter 5's defensive fix EXPANDS y_stack back to the outer catch's
  depth (pads with NIL) so handler Y-indices are in range, but the
  expanded slots are NIL instead of the original values. This is
  enough for catch-all `Other -> exit(...)` clauses (the master_init
  case that surfaced this on Phase 5) but is silently wrong for
  handlers that pattern-match pre-catch Y values on the cross-catch-
  and-shrink path. **Real fix:** refactor y_stack to a Vec-backed
  buffer with a separate `y_top` watermark; `deallocate` moves the
  watermark and preserves the data above; `op_catch` records the
  watermark, not the Vec len; `raise_exception` restores the
  watermark (data above is intact). Trigger to fix: a handler that
  reads pre-catch Y values on the cross-shrink path and observably
  misbehaves (today's master_init catch-all does not).

- **`logger:macro_log/{3,4,5}` BIF short-circuits before the OTP
  handler chain.** DREAM's `bif_logger_macro_log_*` BIFs win
  precedence over the user-module body (Phase 0 BEAM-faithful BIF
  priority, task #71); they emit to DREAM's `backend::emit` (which
  feeds the tracing-bridge backend + the ring) and `return ok`. The
  configured OTP handler chain never runs. This is invisible at the
  current boot path (DREAM's tracing-bridge backend catches every
  event; `logger_simple_h`'s handler is never relied on), but the
  moment user code installs a real handler (Phoenix's
  `LoggerJSON.Formatters.Basic`, an Elixir `:logger_std_h`, etc.)
  the handler's `log/2` callback will silently never fire. Trigger:
  Phase 5+ / Phoenix-Logger handler dispatch + a downstream log
  call going through `?LOG_*` -> `logger:macro_log/3` ->
  `logger:log_allowed/4`. Fix options: (a) remove the BIFs and let
  the user-module `macro_log` body run -- **tried in this session
  and broke `c4_supervisor_max_restarts_exceeded` /
  `g1d_supervisor_restart_end_to_end`:** OTP's `log_allowed/4`
  reaches `proc_lib:crash_report` -> `error_logger:limit_term/1`
  which is `undef` at v0.5. So (a) requires landing the `proc_lib`
  + `error_logger` chain first (substantial substrate work).
  (b) make the BIF fall through to the user-module body when DREAM
  detects a handler beyond the simple bridge is installed -- the
  detect-handler-installed gate requires reading `logger_config`
  from inside the BIF, doable but non-trivial. (c) replicate the
  filter/handler chain inside `do_log` so DREAM's BIF is
  observably equivalent -- duplicates OTP code, but bounds the
  blast radius. **Conclusion:** (a) is the right end state but
  needs the proc_lib + error_logger substrate first. Pull that
  substrate in a Phase 6+ chunk before flipping the macro_log
  intercepts. **Investigation note from this session's spike:**
  the spike trace showed proc_lib.beam DID autoload (frames for
  `proc_lib:crash_report`, `my_info`, `get_messages` etc. appear
  in the stack), but the call to `error_logger:limit_term/1` from
  inside crash_report reported `undef` with an empty stack
  (`{error_logger, limit_term, [1], []}`). That shape suggests
  error_logger.beam either failed to autoload or DREAM has a
  per-process `autoload_already_failed` cache poisoning the retry.
  Worth pinning down *before* re-attempting (a) -- if error_logger
  autoload itself is broken in the supervisor-crash code path,
  flipping intercepts won't be the only fix needed.

- **Process-status liveness checks: BIF-wide Exiting vs Exited gap.**
  `is_process_alive/1` was fixed this session to treat Exiting as
  not-alive (matching OTP's post-trap observable answer). Other
  process-aware BIFs that gate on `table.contains(pid)` or
  `table.get(pid).is_some()` -- e.g. `process_info/{1,2}`,
  `link/1`, `monitor/2`, `unlink/1`, `exit/2`, `register/2` --
  return real data / succeed against a process in `Exiting(_)`.
  OTP traps in many of these and observable returns are post-sync
  (`undefined` for process_info, `noproc` exit signal for link,
  etc.). DREAM's behaviour is observably different for the narrow
  race window between exit start and exit complete. Forcing
  function: a Phase 6+ workload where the observer races with
  supervisor restart and sees stale data via process_info. Real
  fix: a `table.is_alive(pid)` predicate gating each BIF (same
  six-state allow-list `is_process_alive` uses), threaded through
  the BIFs that have a "noproc" / `undefined` branch in OTP.

- **Spawn-restart loop class: BIF-return-type mismatch with supervised
  init.** Iter 49 named the canonical instance: a BIF returning the
  wrong type (atom where integer expected) trips a guard in a
  supervised child's init body, the child dies with `function_clause`
  / `badarg`, the parent's `handle_info({'DOWN', ...})` arm respawns
  the observer, and the new child fails the same way -- 10k+ pids/sec,
  25+ GiB consumed before the BootExecutor returns the error. The
  iter-49 fix (`process_flag(monitor_nodes, _) -> integer`) closed the
  specific instance. Mitigation: the BootExecutor's `SpawnLoop`
  watchdog (cap 1000 live processes, sampled every 64 slots) catches
  any future regression in this class before the host OOMs;
  `BootExecError::SpawnLoopSuspected` names the count, cap, and this
  backlog entry. Other BIFs with the same return-type-shape risk
  remain in the *Known bugs (latent)* iter-46/iter-49 stub list
  (`async_dist`, `sensitive`, `system_flag(system_logger)`, `nodes/2`
  InfoMap, `rand:seed/2`); each lies on read-back and could trip a
  guard in a future caller, but the watchdog now bounds the blast
  radius.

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

- **DONE -- `erlang:apply/3` cross-module dispatch in apply_fun.**
  The apply/3 intercept (lib.rs:5530-5540) does a two-source lookup
  `proc_ctx.module_table.or_else(process.module_table)`. The
  "no proc_ctx" path -- recursive dispatch_loop spawned by
  apply_fun -- falls back to the closure's saved process.module_table
  so a closure body calling `apply(M, F, [...])` for any loaded M
  dispatches correctly. The same two-source pattern is used for the
  autoload presence check, so autoload signals fire when needed.

- **`#[bif]` macro requires hand-written registry entries in
  `dispatch.rs`.** Every BIF is added in two places (the `#[bif]`
  annotation generates the `_inner` function; the registry entry in
  `dispatch.rs` wires it into `BIF_REGISTRY`). A
  `distributed_slice` / `inventory` crate would let the `#[bif]`
  macro emit the registry entry inline. Tooling refactor that gets
  more attractive as the BIF count grows; not urgent at v0.5.

- **DONE -- `nif_start` opcode lowering.** Added `Instruction::NifStart`
  as a no-op marker (same shape as `Line`). `prim_file.beam`,
  `prim_tty.beam`, and `user_drv.beam` (and the dev-time `zip`,
  `elixir_erl`, `Mix.Compilers.*`) now lower cleanly. The marker is
  the compile-time hint that the function body would be replaced by
  a registered NIF; DREAM does not load NIFs and the affected
  modules are intercepted at the BIF level, so the marker just
  falls through to the stub body which raises `nif_error` -- never
  executed in practice. Pinned green on `prim_file` in
  `crates/dreamvm/tests/phase3_otp_module_loadability.rs`.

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
