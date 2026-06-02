# DREAM plan

The rolling plan: *Now* plus the immediately-next item, the
critical-path map to v0.5, and the forward-looking framing around them.
Past items are pruned; the doc is forward-looking and stays small
because the loop reads it every session.

The **durable queue** -- decided-but-not-yet-done work behind *Now* --
lives in `backlog.md`, not here. **Per-crate engineering detail** lives
in each crate's `docs/crates/<name>.md` *Deferred* / *Out of scope*
section. This doc carries neither; it names the current work-unit,
maps the path to the tag, and points at the others.

Target: <=270 lines. A growing backlog is `backlog.md`'s problem, not a
reason to bloat this doc.

See `loop.md` for how to update this file.

## Update protocol

- *Now* is **only** in-progress work plus the immediately-next item.
  Not a running history of the phase. Once a chunk reaches DoD, its
  narrative moves to *Last completed*.
- *Last completed* is **capped at one item** and overwritten on each
  chunk completion -- not appended to. The git log is the canonical
  history; this section is the most-recent hand-off for an agent
  picking up cold.
- A "chunk" is the DoD-reaching unit, not the commit -- a buildout that
  ships across buildout + review-fix + status-flip commits is one
  chunk; replace *Last completed* when the chunk lands, not after each
  commit within it.
- *Recent discoveries* gets distilled and emptied at each loop step. A
  non-empty section after a commit means the loop was not followed.
- Queued work behind *Now* goes to `backlog.md` (cross-cutting in full;
  per-crate as a one-line survey pointer whose detail lives in the
  crate's scope doc). It does NOT accumulate here. *Open questions* is
  for genuinely-undecided items only -- decided-not-done is backlog.
- The *Critical path* table is the agent's "you are here" map. Update
  the status column when a phase closes; leave the DoD column alone
  unless the milestone scope changes.

## Context: why this plan was rebuilt

The previous plan modelled v0.5 as a set of feature chunks (A/B/C/D/K/Z
tiers) bolted onto a working substrate. Running the *real* provisioned
Phoenix tree (OTP 28.3 / Elixir 1.19.4 / Phoenix 1.8.7) proved otherwise:
**booting a real Elixir/Phoenix OTP application is "the rest of being a
real BEAM node" -- a substrate program, not a test flip.** This plan
supersedes the chunk model with a **prereqs-first boot-substrate
program** (Phases 0-7), settled against the erly-prep assumptions in
ADR 0011 and `docs/stewardship/erly-boundary.md`.

## Critical path to v0.5 tag

The "you are here" map. Each phase's DoD is the gate that promotes the
next; nothing parallel until the headline tags. Doc pointers name the
canonical reference an agent reads BEFORE starting that phase.

| Phase | Status | Definition of done | Read first |
| ----- | ------ | ------------------ | ---------- |
| 0 -- Dispatch foundation | DONE | native BIF wins over auto-loaded `nif_error` stubs at every dispatch site; exhaustive `build_bif_table()`; env-gated dispatch instrumentation (task #71) | `docs/decisions/0003-bif-dispatch.md` |
| 1 -- File I/O (erly-first) | DONE | `file:consult` of a real `.app` works end-to-end; `prim_file:*` + `file:*` registered; erly-host adopted (task #70) | `docs/stewardship/erly-boundary.md` |
| 2 -- Dual-impl + BIF gap-fill | DONE | OTP `.boot` executor + dual-AC selector (ADR 0011); survey-driven BIF gap-fill batches 1-5 | `docs/decisions/0011-dual-application-controller.md` |
| 3 -- OTP kernel/stdlib boot | DONE | `application:ensure_all_started(kernel)` reports kernel `running` on the probe at `crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]` flag dropped in the same commit when it goes green) | `docs/process/loop.md` + `docs/crates/dreamvm-interp.md` for dispatch arms |
| 4 -- Elixir + `:logger` boot | DONE | `application:ensure_all_started(elixir)` returns `{ok, _}`, the Elixir `:logger` application boots, and `logger:log(info, _)` runs through the handler chain. Probe at `crates/dreamvm/tests/phase4_elixir_boot.rs` runs on the regular gate (`#[ignore]` dropped at iter 53). | iter 53 commit + `docs/crates/dreamvm-bif-erlang.md` *v0.5 Phase 4 BIF expansion* |
| 5 -- Phoenix + bandit boot | IN FLIGHT | the acceptance app at `acceptance/phoenix_app/` boots; the HTTPS endpoint listens on the per-node port; PubSub + Presence are registered cross-node | the acceptance app source + `acceptance/phoenix_app/lib/` |
| 6 -- G1b assertions | gate | the 4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` (`g1b_liveview_mounts_over_https`, `g1b_pubsub_broadcast_crosses_nodes`, `g1b_presence_diff_crosses_nodes`, `g1b_rolling_reload_keeps_sessions`) flip from `#[ignore]`-d to passing (task #25) | `crates/dreamvm-acceptance/tests/cluster.rs` |
| 7 -- close-out (tag) | gate | G2 smoke personas (#26) green; Z4 perf <=1.5x C BEAM + cold start <100ms (#31, gates the tag); Z5 release-readiness walks (#32); Z6 tag cut (#33) | `docs/process/smoke-test-discipline.md` + `~/projects/dreamvm-docs/roadmap/discussion.md` for the perf bar |

The headline tags only when the real 3-node Phoenix acceptance passes
on the **real binary**:

```sh
cargo build --release -p dreamvm-cli && just acceptance
```

`just acceptance` runs the **G1a + G1b assertions** against three real
`dreamvm-cli daemon` OS processes over mTLS. No in-process "3 logical
nodes" shortcut (mock-the-VM anti-pattern).

## What already works (green on `main`)

The BEAM-node half: 3-node TLS distribution cluster, EPMD registration,
mesh formation, crash / nodedown at the dist-link level, on-demand code
loading from disk, the unified single-scheduler run-loop (reductions +
BIF trap/resume + node drive loop), the Rust `application_controller`
(`dreamvm-application` + the `dreamvm_app_master` boot protocol + the
`dreamvm_boot_driver` BEAM-side script driver), pg cross-node
convergence, and the **G1a** cluster acceptance (4 tests, all green:
formation + TLS handshake into daemon + crash-kill9-survivors-stay-up
+ plaintext-prober-vs-TLS-daemon).

## The empirical loop (Phases 3-5)

Phases 3 / 4 / 5 are not a fixed checklist; they are a serialized,
instrumented **boot -> observe next blocker -> implement -> repeat**
loop. The instrument is the probe at
`crates/dreamvm/tests/phase3_otp_boot.rs` (`#[ignore]`-d so
`just preflight` stays green; run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1` to see the current surface). Single stream;
one missing primitive at a time.

When Phase 3 closes, the same probe (or a successor) drives Phase 4 by
calling `application:ensure_all_started(elixir)`; Phase 5 by booting
the acceptance app. The pattern stays; the entry point shifts.

---

## Now

**Phase 5 iter 2 -- diagnose `Plug.Upload.Supervisor:init/1` `undefined`
exit.** The Phase 5 probe is wired
(`crates/dreamvm/tests/phase5_phoenix_boot.rs`, `#[ignore]`-d) and the
first BIF batch (`binary:split/match/matches/copy/part/bin_to_list`)
landed at the Phase 5 iter-1 commit. The probe now drives
`application:ensure_all_started(dream_acceptance)` through the
transitive dep tree (kernel/stdlib/elixir/logger/phoenix/phoenix_live_view/
phoenix_pubsub/jason/bandit) and gets past the binary:split call site
into `Plug.Upload.Supervisor:init/1`, which raises with reason
`undefined` from `gen_server:init_it/6` -> `proc_lib:init_p_do_apply/3`.
The dispatch trace shows the supervisor init calls
`Elixir.Enum:find_value/3` + `Elixir.System:get_env/1` (reading env
vars), then chardata_to_string + binary:split + a chain ending in
`erlang:raise(error, undefined, _)`. Likely cause: a `nil` / `undefined`
from `os:getenv("TMPDIR")` (or similar) that Plug doesn't fall back from.

**Definition of done:** the acceptance app boots, the HTTPS endpoint
listens on the per-node port, PubSub + Presence are registered. The
4 G1b tests in `crates/dreamvm-acceptance/tests/cluster.rs` flip from
`#[ignore]` to passing.

## Up next

**Iterate the Phase 5 probe.** Run with `--ignored --nocapture` plus
`DREAMVM_TRACE_DISPATCH=1`; the trace tail names the next surface. The
first ~20-30 iters are expected to be BIF gap-fills (binary, Elixir
stdlib helpers, system info) plus the occasional opcode lowering or
substrate fix. After the boot tree reaches a stable point, the G1b
tests in `crates/dreamvm-acceptance/tests/cluster.rs` flip from
`#[ignore]` to passing.

## Last completed

**Phase 5 iter 1 -- probe + binary:* BIFs.** Probe at
`phase5_phoenix_boot.rs` mirrors phase4's shape, drives
`application:ensure_all_started(dream_acceptance)` through the
transitive dep tree, `#[ignore]`-d. New `crates/dreamvm-bif-erlang/src/
binary_mod.rs` adds native `binary:{split, match, matches, copy, part,
bin_to_list}` BIFs. Multi-pattern scan is naive
`windows().position()`; fine for short patterns, can switch to
Aho-Corasick when a perf consumer surfaces. After the BIF batch the
probe reaches `Plug.Upload.Supervisor:init/1`'s `undefined` exit
(*Now*).

**iters 54-58 -- post-Phase-4 cleanup + closes the *Post iters 47-52
issues queue*.** Five iters in one focused buildout pass:

- **iter 54** (`e0f41ea`): autoload-on-miss across all closure-
  dispatch sites (CallFun / CallFun2 / apply_fun_inner regular-
  closure arm / prepare_apply2_dispatch via new
  `Apply2Setup::AutoloadNeeded` variant + caller signal_autoload).
  The iter-53 cross-module fix unblocked the path; iter 54 closes
  the autoload audit so every site tries autoload before declaring
  badfun.
- **iter 55** (`1f6ada3`): unit tests for every iter-47-52 BIF
  (~37 tests across re, unicode, stdlib, exc, io_format); fixes
  one real regression (`characters_to_list_1(Term::int(42))` was
  returning `[42]` instead of badarg). Plus `with_regex<F>(term, f)`
  helper replacing the cloning `unwrap_regex`.
- **iter 56** (`c61ae6f`): cleanup pass -- BootExecutor spawn-rate
  watchdog (`DriveOutcome::SpawnLoop` + `BootExecError::
  SpawnLoopSuspected`, samples every 64 slots, caps at 1000 live
  procs) to fast-fail the iter-49 25-GiB shape; `debug_assert!`
  arity match on gc_bif{1,2,3}; `just check` recipe; opcode-name
  divergence sweep (only `set_tuple_element` + already-known
  `nif_error` are missing, neither on runtime path);
  `splice_and_track_loaded(ctx, dm)` helper centralising the
  splice + push contract; `Apply2Setup` carries `AtomIndex` not
  `String` so trace_dispatch lookups are lazy.
- **iter 57** (`2c556f1`): real per-process `monitor_nodes` counter
  on `ProcessFlags`. Closes the iter-49 stub.
- **iter 58** (`bae59a7`): closes the iter-46/49 "stubs that lie"
  set -- `async_dist` + `sensitive` tracked per-process,
  `system_flag(system_logger, _)` tracked per-VM in
  `OnceLock<Mutex<Term>>`, `rand:uniform/1` returns real random
  integers via thread-local xorshift64.

**iter 53 -- Phase 4 close-out: cross-module closure dispatch + binary_to_atom.**
Two fixes together unblocked the Elixir Logger boot, closing the
Phase 4 DoD. Probe at `phase4_elixir_boot.rs` drops `#[ignore]` and
joins the regular gate.

1. **`op_call_fun` / `op_call_fun2` regular-closure dispatch was
   one-module wrong.** The label resolved against `self.cur_module`
   -- the caller's module, not the closure's defining module. When
   `:lists.map` invoked a fun defined in `Logger.Formatter`, the
   label landed on a random offset of `lists.beam` and executed
   whatever bytecode lived there -- the `@deprecated` literal of
   `Elixir.Enum`, returned for every input element. Diagnosed via
   the step-by-step isolation probe at
   `crates/dreamvm/tests/phase4_regex_split_diag.rs` which proved
   `re:run` and `Elixir.Regex.split` were correct in isolation;
   only `Enum.map` + closure showed the divergence. The fix mirrors
   `apply_fun_inner`'s already-correct arm: prefer `cur_module` if
   the names match, else `process.module_table.get(closure.module)`.

2. **`erlang:binary_to_atom/{1,2}` + `binary_to_existing_atom/{1,2}`
   + `atom_to_binary/{1,2}` BIFs.** The
   `Elixir.Logger.Formatter:compile/1` comprehension's case body
   does `binary_to_atom(Code, utf8)` to convert format-pattern keys.
   The user-module body raised `nif_error(undefined)`.

**iters 47-52 -- Phase 4 buildout: substrate for the Elixir boot.**
Six iters added the BIF surface and IR features that took the probe from
"unable to start elixir" through to "elixir application running and
:logger Elixir app booting":

- **iter 47** (`297ada6`): `bs_skip_utf8` opcode 139 IR lowering +
  `erlang:error/3` BIF. Required to unblock `string:to_integer/1` and
  the unicode wrapper's `error_with_info` cascade.
- **iter 48** (`b723be7`): `unicode:characters_to_list/{1,2}` native
  BIFs (UTF-8 / Latin-1 flattening of chardata),
  `erts_internal:list_to_integer/2` (helper behind
  `string:list_to_integer/1`).
- **iter 49** (`b723be7`): `io:setopts/{1,2}` BIF intercepts (no real
  io_server at v0.5; placeholder group leader never replies), and the
  critical `process_flag(monitor_nodes, Bool) -> integer` fix (atom-
  return was triggering a `rpc:start_nodes_observer` spawn-restart loop
  that consumed 25+ GiB before failing -- documented in
  `backlog.md` *Known bugs (latent)*).
- **iter 50** (`d80afae`): `erlang:system_info(endian)` (Elixir's
  System.endianness/0) + `prim_tty:isatty/1` native BIF (prim_tty.beam
  can't IR-lower due to opcode 179 nif_start).
- **iter 51** (`305ad4a`): autoload on external-fun dispatch
  (CallFun / CallFun2 / apply_fun_inner). External funs like
  `&Logger.default_formatter/0` were declaring `badfun` if the target
  module wasn't already in module_table. Plus `gc_bif3` opcode 152
  + `erlang:binary_part/{2,3}` (the BIF gc_bif3 was demanding).
- **iter 52** (`cdec086`): `re:compile/{1,2}`, `re:run/{2,3}`,
  `re:inspect/2` native BIFs backed by Rust's `regex` crate. OTP's `re`
  is a PCRE2 wrapper that DREAM cannot lower (re.beam uses
  bs_get_float2). Plus the `is_bitstr` opcode-129 spelling alias
  (Elixir.Regex.beam emits the older genop name).

After iter 52 the probe reaches `Logger.Formatter:compile/1` inside the
`:logger` application's start callback, where the comprehension over
`Regex.split(...)` triggers the `Enum.drop` function_clause described
above.

**iter 46 -- Phase 3 close-out: kernel `running`, #[ignore] dropped.**
Seven fixes across four crates closed the gap from `global_name_server`
to kernel `running` (commit `54ac361`):

1. `process_flag/2` tuple form: `net_kernel:monitor_nodes/2` calls
   `process_flag({monitor_nodes, MapOpts}, Flag)`. The BIF previously
   fell to catch-all badarg. Return `0` (previous subscription count)
   so `true = is_integer(0)` passes and `global_name_server:init/1`
   continues.

2. `erlang:nodes/{0,1,2}` BIFs: NIF stubs in `erlang.beam`; `global:init/1`
   calls `nodes(visible, #{connection_id => true})`. All three return `[]`
   (no connected peers in single-node VM). Registered in BIF_REGISTRY.

3. `process_flag/2 message_queue_data`: `logger_olp:init/1` sets this to
   `off_heap`. Accept `on_heap | off_heap`, return `on_heap` as previous
   value.

4. `erlang:system_flag/2` BIF: `logger_proxy:init/1` calls
   `system_flag(system_logger, self())`. Stub for `system_logger` returns
   `undefined`; dispatches as bif instead of falling to `erlang.beam`'s
   nif_error stub.

5. `erts_internal:scheduler_wall_time/1` intercept: `kernel_refc:init/1`
   calls this to disable scheduler-wall-time measurement. Added to
   `dispatch_erts_internal_bif`; returns `false` (previously disabled).

6. `init:get_arguments/0` + `get_argument/1` nouser flag: `user_sup` looks
   for `-nouser`; if found, returns `nouser` from `get_user/1` and
   `init/1` returns `ignore`. `supervisor_bridge` converts `ignore` to
   `normal` exit; the `user` child is `restart => temporary` so the
   kernel supervisor accepts it. DREAM runs headless; `user_drv.beam`
   cannot be autoloaded (uses `bs_skip_utf8`, opcode 139).

7. `rand:seed/2` + `rand:uniform/1` stubs in bif-inet: `global:init/1`
   calls both. `rand.beam` uses `bs_get_float2` (opcode 118) which DREAM
   cannot autoload. Stubs return `ok` and `1` respectively.

**iter 42 -- `Dispatcher<P>` extraction (lift the LLVM
compilation-size ceiling, land the right architecture).** Four
commits (`e3d3aa2`, `ff8fc50`, `d9c8930`, `93a6f99`,
`b59945c`) that turn the v0.4 stateless `Dispatcher<P>` (a
`PhantomData<P>` wrapper) + the 4720-line `dispatch_loop` free
function with body-local macros into the per-slot
`Dispatcher<'a, 'ctx, P>` struct + 108 `op_*` methods.

- **Stage 1 (`e3d3aa2`, `ff8fc50`)**: scaffold the new
  stateful `Dispatcher<'a, 'ctx, P>` struct (process,
  cur_module, bif_table, proc_ctx, preemptible), the
  `DispatchStep` enum (Continue / Halt / Yield / Wait /
  WaitTimeout / Trap / Hibernate / ModuleNotLoaded), and the
  four helper methods (`finalize_step`, `tail_return_step`,
  `signal_autoload`, `float_op_result`). `dispatch_loop` is a
  5-line trampoline; `Dispatcher::run` runs the per-slot loop
  + reduction boundary; `dispatch_instr` holds the giant
  match. The scheduler call site in `dreamvm-sched` updated
  to the new API. First-pass shape had `#[inline(always)]` on
  dispatch_instr + retained body-local macros (a half-step
  that did not lift the LLVM ceiling).

- **Stage 1.5 (`d9c8930`)**: review fix — dropped
  `#[inline(always)]`, deleted the four body-local
  `macro_rules!` blocks (`raise_exc!` / `signal_autoload!` /
  `tail_return!` / `float_op_result!`), translated every arm
  identifier to `self.process` / `self.proc_ctx` /
  `self.bif_table` / `self.cur_module` so the helper-method
  calls don't conflict with rebound locals borrowing self,
  wired the four helpers live (dropped
  `#[allow(dead_code)]`). 80 compiler-driven borrow fixups
  (column-precise `&` / `&mut` insertion). Two manual
  NLL-shape fixes in CallExt / CallExtOnly autoload paths
  (capture `let can_autoload = ctx.code_server.is_some();`
  before the `self.signal_autoload` re-borrow). Harness
  thread stack reverted 256 MB → 48 MB. The system_limit
  guard fires at depth 256 as before — confirming the
  iter-41 thesis that the prior overflow was inline(always)
  frame bloat, not a real per-level stack-cost increase.

- **Stage 2 (`93a6f99`)**: extracted 108 opcode arm bodies
  from `dispatch_instr` into per-variant `op_*` methods on
  `Dispatcher`. `dispatch_instr` shrunk from ~4500 lines to
  ~336 lines of one-liner dispatch arms. Method-level
  granularity throughout (the plan accepted family
  granularity for guards / float / bif / bitstring / map /
  select / movement / misc; per-method gives iter 43+
  instrumentation knobs a dedicated home without further
  extraction). Per-opcode commentary moved into the
  corresponding method's `///` doc block.

- **Stage 3 (`b59945c`)**: ceiling-relief assertions landed.
  iter-38 `DREAMVM_TRACE_RETURN` env-gated `eprintln!` in
  `op_return` (companion to `DREAMVM_TRACE_TAIL_RETURN`).
  iter-39 `Apply2Setup` reshaped into `UserCall` /
  `BifResult` enum with the Phase 0 BEAM-faithful BIF
  priority check added to `prepare_apply2_dispatch`'s
  external-fun arm; both apply/2 intercept sites (CallExt
  non-tail + CallExtOnly tail) handle the new variant —
  write value into x_regs[0] and advance IP or
  tail_return_step, route raise via
  `InterpError::Exception`. Both changes previously tripped
  the LLVM ceiling under the v0.4 dispatch_loop; both land
  cleanly post-extraction.

All 176 dreamvm-interp lib tests pass; `just preflight`
green; Phase 3 probe surface unchanged (still
`{badmatch, undefined}` in the kernel on_load worker).
The architecture is now in the shape iter 43+ needs.

- **iter 39** (commit `2571370`): the slot-budget yield path
  (when `fcalls <= 0` -> `YieldStrategy::should_yield` true)
  returned `InterpError::Yielded { resume_ip }` WITHOUT saving
  `cur_module` into `process.dispatch_module`. On resume,
  `cur_module` fell back to the task's *entry* module via
  `Arc::new(module.clone())`, and the dispatcher then indexed
  the resume IP against the wrong instructions array --
  surfacing as `InstructionPointerOutOfRange` (small entry
  module) or a silent `function_clause` / mis-dispatched opcode
  (entry module happens to have an IP that index-lands on a
  foreign FuncInfo / Label). The bug fires at *exactly* 3
  cross-module CallExts in a row, because the slot budget
  (4000 reductions for `LatencyPolicy`) runs out mid-third-
  iteration of any caller doing `f(P) -> g(P), ...` over a list
  with that pattern. The phase3 probe's iter-3 wedge ("iter-3
  of strip_path crashes inside filename:join") was a direct
  consequence -- not a filename:join bug, not a strip_path bug,
  just the dispatcher dropping `cur_module` on yield. ONE LINE
  FIX: identical to what `Wait` / `WaitTimeout` already do when
  parking on receive. Isolation test
  `crates/dreamvm/tests/iter39_filename_join_iso.rs` drives the
  same shape (`walk([P|R]) -> J = filename:join([P]), [J |
  walk(R)]`) over 3 ebin paths; PASS post-fix, CRASH pre-fix.
  `InstructionPointerOutOfRange` now carries the `module` name
  so future desyncs surface with diagnostic context.

- **iter 40** (commit `0a0b932`): `erlang:process_info/2`
  accepts the list-of-keys form with OTP's `ERTS_PI_IX_ALWAYS_
  WRAP` semantics (bare `[]` absence sentinels from the single-
  key form get wrapped as `{key, []}` in the list form, or the
  FIRST one crashes `lists:keyfind`). Closes proc_lib's
  crash-report cascade (`exit_p -> crash_report/4 ->
  my_info_1/3 -> process_info(self(), [Keys])`) that was
  swallowing the *real* on_load error as `undefined ->
  lists:keyfind badarg`. Also stubs `dictionary` / `heap_size`
  / `stack_size` / `reductions` keys.

- **iter 41** (commit `938db7c`): `erlang:monitor/2` accepts a
  registered atom-name target. Resolves via the name registry;
  on miss, delivers an immediate
  `{'DOWN', Ref, process, Name, noproc}` to the caller's
  mailbox carrying the atom name as the target field.
  `init:run_on_load_handlers/0`'s `monitor(process,
  init__boot__on_load_handler)` now returns a real ref and the
  DOWN message, so the receive matches the no-handler case.
  `deliver_immediate_down_term` is the new generalized helper
  the existing pid-only `deliver_immediate_down` delegates to.

- **`function_at_ip` FuncInfo fast-path** (commit `ba649f6`):
  When `ip` lands on a `FuncInfo` opcode, resolve through its
  operand directly instead of via the largest-entry-label-<=
  ip heuristic (which off-by-ones at every function boundary).
  Real bug that previously misnamed Return-frame mappings and
  live `process_info` stacktraces. Regression test in
  `dreamvm-ir/tests/lower_tests.rs`. Surfaced while diagnosing
  iter-3 stack traces; the iter-3 wedge stacktrace that
  previously misnamed the raise site `fun_info/2` now
  correctly names `fun_info_mfa/1`.

Architectural concern surfaced + scheduled: `dispatch_loop` is
at LLVM's debug-build compilation-size ceiling. Initially
classified as v0.6 -- that was wrong, it's a Phase 3 enabler.
Scheduled as iter 42 (the *Now* item). See
`docs/process/backlog.md` *Architecture follow-ups* for the
minimum-viable-fix shape.

**iter 36 + 37 + 38 -- Phase 3 diagnostic infrastructure.**
Three cohesive commits that together turned the iter-36 "silent
child wedge" into a named function-clause crash with a real
stack trace and per-process snapshot:

- **iter 36** (`render_process_snapshot` + sentinel-aware tail
  pops): the wedge snapshot now reports each process's
  registered name, current `dispatch_module` (the redirect
  target, not the lazy first-entry module), mailbox depth, and
  per-message preview, with the `application_controller`
  placeholder flagged explicitly. Three unguarded
  `APPLY_FUN_RETURN_SENTINEL` tail-pop sites in `dispatch_loop`
  (the `process_bif_table` / `ets_bif_table` / `ets_ho_bif_table`
  CallExtOnly arms) were routed through `tail_return!()` so a
  closure body whose final action is a tail BIF no longer pops
  the sentinel and loads `usize::MAX` as the next IP. Regression
  in `autoload_code_path::closure_tail_process_bif_*`.

- **iter 37** (uncaught-error stacktrace + FuncInfo MFA):
  `Exception::captured_stack` carries a materialised
  `[{M, F, ArgsOrArity, Loc}, ...]` trace set by
  `raise_exception` at the uncaught-raise site, propagated up
  through any apply_fun re-throws, and surfaced by the scheduler
  as `{value, stack}` for `Class::Error` (matching OTP's
  `terminate_proc`). The `FuncInfo` opcode synthesises its
  M:F:A from the opcode operand directly (not via
  `function_at_ip`, which off-by-ones at FuncInfo boundaries)
  and packs the live `x_regs[0..arity]` as the args list of the
  top stack frame. The relative IP is packed into the location
  slot as `[{ip, N}]` on the uncaught-error capture path only
  (opt-in via `with_ip_diagnostic` on `build_stacktrace_term`),
  so BEAM code that pattern-matches the trace as a value keeps
  the OTP-faithful `[]`.

- **iter 38** (env-gated runtime traces): three env knobs --
  `DREAMVM_TRACE_TAIL_RETURN=1` (every `tail_return!()` and the
  BIF-tail-pop site emit `from -> to_ip + to_mod`),
  `DREAMVM_TRACE_FUNCINFO=1` (the FuncInfo raise site dumps the
  call_stack), and the existing `DREAMVM_TRACE_DISPATCH=1` --
  composed surface the iter-3 wedge: paths 1 and 2 complete
  through `lists:reverse -> code_server:1611`, but path 3
  returns from `system_info` into `filename:major_os_type` and
  never reaches `lists:reverse`; the next emitted event is the
  FuncInfo raise at `erlang.beam:989`. Plus `iter37_ir_dump.rs`,
  a `#[ignore]`-d IR walker (`DUMP_MODULE`, `DUMP_IP`,
  `DUMP_CONTEXT`, `DUMP_LABEL`, `DUMP_LABEL_REFS`,
  `DUMP_FN_NAME`/`DUMP_FN_ARITY`, `DUMP_ENTRIES`) to map
  observed IPs back to opcodes.

The iter-36 backlog item "render_process_snapshot shows the
application_controller placeholder as Runnable module=<no-task>"
is closed by iter 36's labelling path. Two of the four iter-36
follow-ups still open in backlog (the `set_trace_pid` drop
guard; the external-fun -> BIF mis-route through user-module
body) remain; they did not affect the wedge surface so were not
required to ship iter 36.

**iter 35 -- `erl_prim_loader:read_file_info/1` + `list_dir/1`
intercepts (delegate to `prim_file:*`).** After iter 34 the
probe surfaced `erl_prim_loader:read_file_info/1` -- real
filesystem access during code_server's code-path verification.
The intercept delegates to DREAM's existing
`prim_file:read_file_info` BIF (single source of truth for the
FileInfo shape) and remaps the error path: prim_file returns
`{error, Posix}` whereas erl_prim_loader returns the bare atom
`error`. `list_dir/1` gets the same delegate-and-remap shape.
The dispatch_erl_prim_loader helper now also receives the
`bif_table` reference (refactored to take args + ctx + bif_table)
so it can perform the lookup + dispatch inside the intercept.

The probe now walks through all 3 code-path read_file_info
checks + the subsequent lists:reverse / filename:join / os:type
normalization loop, then parks silently. Iter 36 in *Now* will
instrument the wedge-detector to name which process is stuck and
why.

**iter 34 -- `erl_prim_loader:*` + `init:*` intercept expansion.**
After iter 33 the probe walked into code_server's code-path
resolution and surfaced three OTP-named-process requests in
sequence:

1. `erl_prim_loader:get_path/0` -> `{ok, [Charlist...]}` (intercept
   reads the scheduler's `CodePath` and formats it as the OTP
   shape). New `dispatch_erl_prim_loader` helper wired in both
   CallExt and CallExtOnly arms next to the existing `init:*`,
   `code:*`, and `application_controller:*` intercepts.
2. `init:code_path_choice/0` -> `relaxed` (the canonical v0.5
   default; `strict` would force symlink-resolved paths which
   DREAM does not yet model).
3. `init:archive_extension/0` -> `"ez"` (OTP's
   command-line-overridable canonical default).

Each is a small intercept (no BIF table entries needed). The
batch is named iter 34 because they're a cohesive unit -- the
single trace tail after iter 33 surfaced all three in the same
slot's progression through code_server.beam. The next surface
is `erl_prim_loader:read_file_info/1` (real filesystem read) --
iter 35 in *Now*.
iter 32 unblocked the `code_server` child's progress through
`erlang:register/2`, `erlang:process_flag/2`, `ets:new/2`,
`ets:whereis/1`, and `erlang:pre_loaded/0`. The child now reaches
line 100 of `code_server.erl`:
`Loaded0 = init:fetch_loaded()`. `init:fetch_loaded/0` is in
`init.beam`, but its body sends a message to the registered `init`
process and waits for a reply. DREAM has no `init` process; iter 18
chose dispatch-layer intercepts for `init:*` instead of running
init.beam's body, so we need a `fetch_loaded` intercept too.

**Definition of done:** add an `init:fetch_loaded/0` intercept
returning the list of currently loaded modules (DREAM's
`code_server.module_table` keys, or simpler: `[]` for v0.5 since
code_server uses the list only to populate its moddb ETS table
which is then queried by `is_loaded/1`; with `[]` the moddb is
empty and `is_loaded/1` returns `false` for every module --
matching DREAM's "module is loaded the moment code_server is
asked" semantics).

## Last completed

**iter 32 -- `code_server` child boot progress (apply/2 cross-
module + ets:new named_table + erlang:pre_loaded/0).** Three
distinct fixes that together let the spawned child run through
the first ~30 instructions of `code_server:init/3`:

1. `apply/2` intercept (both CallExt and CallExtOnly arms) was
   assuming the closure's body lived in the calling module's
   instruction stream -- correct when `code_server` invokes a
   closure built inside `code_server`, wrong when the child's
   entry MFA is `erlang:apply/2` invoking a closure from a
   different module. The intercept now resolves the closure's
   defining module via `ctx.module_table` (with the
   `process.module_table` fallback iter 30 wired up) and swaps
   `cur_module` before jumping.
2. `ets:new(Name, [named_table, ...])` was always returning the
   Tid; OTP returns the atom `Name` when `named_table` is set.
   `code_server.erl:95` does `Db = ets:whereis(ets:new(...
   [named_table, ...]))` and `whereis/1` requires an atom -- the
   pre-fix path raised `badarg` inside the child silently.
3. `erlang:pre_loaded/0` had no DREAM BIF; the child's
   `foreach(fun(M) -> ets:insert(Db, ...) end, erlang:pre_loaded())`
   raised `undef`. Wired a native BIF returning `[]` (the
   foreach becomes a no-op; safe because DREAM autoloads from
   the code path rather than embedding a pre-loaded module set).

Probe now reaches `init:fetch_loaded/0` (the next intercept that
needs to land) -- iter 33 in *Now*.

## Up next

The UTF segment family continues: after utf16 lands the probe
surfaces `bs_get_utf32` (genop 142). OTP lowers utf32 differently
-- not its own opcode body but `bs_get_integer2` + an
`i_bs_validate_unicode_retract` step that rolls back the position
on a non-codepoint value. DREAM can either follow OTP's compose
(a separate validate step) or implement utf32 as a single IR
variant with the validate inline; the latter is the natural fit
for DREAM's commit-on-success discipline. iter 26 will pick a
shape and commit. The skip variants (`bs_skip_utf{8,16,32}`,
genops 139/141/143) are not used by `unicode.beam` per the source
inspection; defer until the probe surfaces one.

The `backlog.md` *Phase 3 design-pass follow-ups* section carries
lower-priority cleanups (`cached_module_repr` Mutex,
`dispatch_code_bif` splice helper, the
`prim_file:read_file_info` calendar-time follow-up,
`init:get_argument` plumb-in) -- pull when an iteration window
opens. The `just gate` vs preflight workflow gap (snapshot
regression slipped past iters 19/22/23 locally) wants a thin
`just check` recipe between gate and preflight -- backlog item.

## Scope decisions (v0.5, carried)

- **OTP-AC is the v0.5 boot driver (ADR 0011).** The Rust
  `application_controller` (`dreamvm-application`) coexists as the
  selectable alternative + benchmark substrate;
  temporary-pending-convergence onto erly's OTP-service hosts.
- **File I/O + io_lib are erly-first**
  (`docs/stewardship/erly-boundary.md`): consume `erly-file-host` +
  `erly-io-lib`; DREAM keeps the thin registration / dispatch wrapper.
- **Acceptance = representative committed LiveView fixture, DB-free,
  3 real OS processes.** Counter + PubSub + Presence; deps built (not
  committed) per ADR 0010; `just acceptance` spawns three
  `dreamvm-cli` processes.
- OTP stays pinned at 28.3 (bump only if a Phoenix dep forces it);
  cross-node reload is `code:load_file`-style (`relup` / `appup` /
  `release` off the critical path).

## Known landmines (per-phase, surface when the loop reaches them)

These are documented bugs and gaps whose trigger is a specific phase.
A fresh agent should expect them when the named phase opens; full
detail in `backlog.md`.

- **Phase 4 -- `logger:macro_log` short-circuits the OTP handler
  chain.** DREAM's BIF wins precedence and emits to its tracing
  backend before the configured `:logger_std_h` / Phoenix handler
  runs. Invisible at iter 12 (when the simple bridge was the only
  handler); fires the moment `:logger` installs a real handler at
  Phase 4. See `backlog.md` *Known bugs (latent)* for the fix
  options.
- **Phase 5 -- `spawn_opt(F, O)` with non-zero `fun_arity`** raises
  `badarg` synchronously instead of the OTP spawn-then-child-crash
  shape. Not exercised by current boot path; could surface in
  Phoenix's worker patterns.
- **Phase 7 -- cold-start <100ms target has no benchmark harness
  yet.** Z4 cannot gate the tag until one exists in
  `crates/dreamvm-acceptance` (or a sibling). See `backlog.md`
  *Phase 7 readiness*.

## Task-list reconciliation (the #1-72 map)

The open tasks map onto the phases as follows; closed tasks built the
foundation ("what already works" above).

| Phase | Open tasks |
| ----- | ---------- |
| 0 -- Dispatch foundation | (done; #71 closed) |
| 1 -- File I/O | (done; #70 closed via 1A+1B+1C+1E+1F) |
| 2 -- Dual-impl + gap-fill | (done; setup + batches 1-5) |
| 3 -- OTP boot | #72 (empirical loop, OTP leg) |
| 4 -- Elixir/:logger boot | #72 (empirical loop, Elixir leg) |
| 5 -- Phoenix/bandit boot | #72 (empirical loop, Phoenix leg) |
| 6 -- G1b assertions | #25 (Phoenix-boot acceptance) |
| 7 -- close-out | #26, #31, #32, #33 + quality tail in `backlog.md` |

**#72** ("boot the Elixir + logger + Phoenix OTP application tree") is
the empirical loop itself; it spans Phases 3-5 and is not a single
chunk.

## Recent discoveries

(empty)

## Open questions

Genuinely-undecided items only. Decided-but-not-done work is in
`backlog.md`; per-crate questions live in each crate's scope-doc *Open
questions* section.

- pg `data_publisher` (OTP-29) vs legacy `sync` (OTP 23-28) wire-form
  compat.
- OTP 28.3 -> 29 coordination with erly (DREAM bumps deliberately).
- Oracle generators as true regenerators vs spot-checkers -- deferred
  ADR-0008 decision; no forcing function this milestone.
- `erly-file-host` host-loop shape (driver-supplied waiting) vs DREAM's
  trap/resume convention -- confirm the seam matches the K1 async-BIF
  trap model when a Phase 3 iteration drives `file_server_2`.

## Erly drift watch

`../erly` changes under us; build breaks on upstream API drift are
expected -- accommodate minimally on the dreamvm side, do not fix erly,
route genuine erly concerns to the erly workspace. The erly-prep this
program assumes (`NodeSubstrate` seam, `erly-file-host`, `erly-io-lib`
consumption) is coordinated through the erly workspace.

**Verify erly-prep before consuming new erly surface.** Phase 0 (BIF
dispatch) was DREAM-only -- started regardless of erly. Before pulling
new erly surface, confirm the erly-prep actually landed on erly `main`
(check erly's `docs/process/plan.md` *Last completed* / erly `main`;
do not assume the prep is in place from this plan alone).

## Post-v0.5 (where this leads)

Not v0.5 scope; named here so the fresh agent has the trajectory:

- **North star: pure-Rust DREAM** via the `NodeSubstrate` seam (ADR
  0011, `docs/stewardship/erly-boundary.md`,
  `docs/crates/dreamvm-node-substrate.md`). erly's OTP-service hosts
  become generic over a trait DREAM implements; the Cargo-feature
  build that excludes the OTP-interp boot path is the single
  pure-Rust binary.
- **v0.6+ hardening**: multi-tenant primitives, cluster ops, full
  observability stack, JIT Tier 2 + ThroughputPolicy (deferred from
  v0.5; the LiveView workload is IO/latency-bound). See
  `docs/design/02-roadmap.md` *v0.6+*.
- **1.0 stability commitment** per ADR 0007: triggers on stable
  production-shape use + >=1 external consumer + ~3 months API soak.
  v0.5 is the first 1.0-eligible milestone.
