# dreamvm-interp

Layer: 7 (see `crates/xtask/src/main.rs::layer_map`)

## Per-VM init boot gate

Interactive boot uses a typed `InitStartedGate` instead of process-global
state. Each VM constructs one disarmed gate in its scheduler environment;
sibling schedulers share it, while independent or recreated VMs receive fresh
instances. The scheduler clones the gate into `ProcessBifCtx`, so
`init:notify_when_started/1` always subscribes against the caller's exact VM.
Peer, `-noshell`, and tool-launcher paths leave their gates disarmed and retain
the immediate `started` response.

## Prepared module loading

`ProcessBifCtx` carries the VM's typed prepared-code registry into
`finish_loading/1`. The prepare and finish calls need not run in one scheduler
slot or on one sibling scheduler. Finishing consumes the reference exactly
once, then parses, lowers, and commits through the normal code-loading pipeline.

## Per-VM code invalidation

`CodeLoadEpoch` is a typed monotonic generation owned by the scheduler
environment. Every process slot and standalone interpreter context carries an
explicit `Arc<CodeLoadEpoch>`. Export-call caches validate that generation plus
the dispatch-table snapshot identity before reusing an entry.

Code-loading paths bump the epoch with Release ordering after installing the new
table snapshot. Interpreter and JIT readers use Acquire loads, so observing a new
generation also observes the corresponding code. Independent VMs never consult
the same epoch.

## Gate-2 dispatch performance -- current state + path to parity (canonical home)

> **v0.7 UPDATE: this is now active.** v0.6 shipped; perf is the v0.7
> program (ADR 0023, parity-or-best-safe-Rust). This is the owner-doc home
> for the dispatch loop. The key v0.7 conclusion: the **interpreter-side
> dispatch levers are EXHAUSTED** (superinstructions measured + reverted,
> switch->threaded a measured regression, move-elim closed, operand
> pre-resolution done -- see `docs/perf/experiments/dispatch-levers.md` +
> `docs/design/threaded-dispatch-feasibility.md`). So the dispatch closer is
> NOT a further interpreter lever -- it is the **type-specializing JIT**
> (`dreamvm-jit-cranelift.md` + `docs/perf/experiments/jit-tier2.md`). **UPDATE
> 2026-07-01:** the JIT S3 program shipped (S3a inlining + scratch-reuse = 1.6-3.7x
> over interp at realistic head sizes, behind `unsafe-jit`, now in CI) and PINNED
> the remaining dispatch wall: it is NOT re-entry (S3d proved that) but Tier-1 SHIM
> execution -- the per-op `Term` boxing/unboxing work. So on the classic dispatch-
> bound classes here (fib/sieve, which recurse/loop and can't form a JIT region),
> the current JIT is actually a NET LOSS (leaf-via-seam), and the real closer is
> **Tier-2** (unbox `Term` / eliminate the shims) + **S3b** (loops/recursion). The
> parallel-scaling half (R6) LANDED for compute-bound work (`dreamvm-sched.md`). The
> gap analysis below remains the canonical record of WHY the interpreter cannot
> close it alone.

**The gap.** On throughput-bound / compute work DREAM runs ~26x C BEAM
per thread (saturation), ~46x on fib (near-pure dispatch), ~10-14x sieve,
~10-12x gen_server. It is almost entirely **interpreter dispatch cost**,
and it is structural to the chosen shape:
- The hot loop is a `match` over ~592 `Instruction` variants. LLVM emits a
  jump table, but the hot state (`x_regs`/`y_stack`/`ip`/`fcalls`/module)
  lives behind `&mut Dispatcher` -- a pointer -- so each handler loads and
  stores through memory. C BEAM's threaded code keeps the reduction
  counter, stack top, and instruction pointer pinned in machine registers,
  and its loaded code *is* an array of handler addresses (zero per-op
  decode). That delta -- memory-resident-pointer-state + tagged-enum decode
  vs register-resident + address-threaded -- is the irreducible residual.
- fib isolates exactly this (no GC, no messaging, no copy), which is why
  it is the worst and why **fib-at-1.5x is structurally unreachable** by
  any interpreter tweak.

**Levers EXHAUSTED + proven insufficient (do not re-attempt without new
evidence):**
- IR instruction-count reduction (Move elimination): CLOSED -- erlc's SSA
  passes already coalesce every move that reaches bytecode (zero on the
  real corpus; see the move-elim assessment section).
- Operand pre-resolution: DONE (operands pre-resolved at lower time).
- Superinstructions: MEASURED + REVERTED -- fusing the top opcode pair cut
  dispatch count ~9% but *regressed* fib +8-19% because adding match arms
  perturbs LLVM's layout of the inlined ~592-variant match (the C12-C16
  codegen-layout ceiling: dispatch-count is not a proxy for wall-clock in
  this loop).
- Switch -> threaded dispatch (`become`/`musttail`): NO-GO -- nightly-only
  (DREAM pins stable; E0554) AND measured a *regression* on DREAM's shape
  (fn-pointer table 3.2-3.6x slower; `become` 1.4-1.8x slower at 256
  variants). The threaded-code win does not transfer because the hot state
  is pointer-resident, not register-resident. See
  `docs/design/threaded-dispatch-feasibility.md`.

**Remaining cheap squeeze levers (narrow the residual, never close it;
pull opportunistically, NOT ahead of parity):**
- Sound exact-X-register rootset -- reclaims the ~19% sieve lever the C12
  revert cost (the GAP-9 correctness fix roots the full X file; a *sound*
  exact-live-X source needs an interp-lowering origin, the thing GAP-9
  proved cannot be faked). See the GC backlog entry.
- Batch the reduction / `should_yield` check (every N instructions, not
  every one) if profiling shows the per-op cost model is non-trivial.
- Tighten the immediate-only fast path (fib is all small ints; make that
  branch-free).
- Out-of-band superinstructions -- fuse hot pairs in a SEPARATE handler
  path that does not perturb the megamorphic match's layout (the prior
  attempt failed by growing the inline match).

**The real ceiling-raiser (the eventual answer): the JIT.** A tiered
method JIT (`dreamvm-jit-cranelift`) is the only thing that closes the
dispatch cliff to ~2-4x. See that crate's "Current state -> Gate-2
(sequenced path)" section for the honest multi-quarter scope (non-leaf
call ABI, GC stack maps, deopt, reduction accounting, tiering). It is a
1.x milestone, NOT v0.6. A BeamAsm-class template JIT buys ~2x; an
optimizing cranelift JIT can do better on compute-bound code.

**The reframed bar (authoritative: ADR 0019; see also ADR 0018).** v0.6
perf is gated on the *application* aggregate under realistic parallel load,
NOT pure-dispatch microbenches. ADR 0019 makes the bar per-workload-class:
the dispatch-dominated classes (fib + message-saturation) are documented at
"best-achievable by the in-scope interpreter" -- the structural cost of a
safe-Rust switch interpreter measured against a copy-patch-JIT C BEAM whose
own interpreter is already computed-goto threaded code (the pinned `erl`
reports `emu_flavor=jit`, so the comparison is interpreter-vs-JIT and the
1.5x target is structurally unreachable by any v0.6-scoped interpreter
lever). The production commitment is the **aggregate application gate**
(Application-latency, a hard v0.6 release-readiness gate): benchmark a *realistic*
mixed app (compute+IO+messaging+GC) under parallel load within ~1.5x of the
BeamAsm oracle, with flamegraph attribution. Most production BEAM is
message/IO/GC-bound (where C4 + the scheduler + the mailbox are already
competitive and the dispatch cliff barely shows); Application-latency measures it
rather than asserting it. The DREAM Cranelift JIT is the named 1.x
ceiling-raiser, not a v0.6 lever (its ~2x-4x ceiling cannot close ~26x-46x);
interpreter IR/dispatch-encoding rework is closed as a v0.6 lever (measured
exhausted). Parallelism (`dreamvm-sched` R6) is scaling-hygiene -- it stops
DREAM getting *worse* with cores but does not close a per-thread gap.

**Data point -- compile-time dispatch cost (qlc parse transform, 2026-06-20).**
The cliff shows at *compile* time too, not just at runtime: `dream escript`
source-compiling a module with several `qlc:q` join-comprehensions runs the qlc
parse transform on DREAM's interpreter at ~6s per join-query (vs milliseconds on
C BEAM), so a multi-join driver overruns a normal test timeout. The qlc *runtime*
answers are byte-identical to OTP (the `dream_qlc_engine_diff` differential lock
proves it); only the source-compile latency differs. This is the same dispatch
residual measured at the compiler -- the qlc transform is dispatch-heavy stdlib
bytecode -- NOT a qlc-engine bug and NOT a new lever. The fixture compiles with
`erlc` (the real-world qlc usage: apps ship compiled `.beam`) to isolate the
engine; closing the source-compile latency is the same JIT/dispatch work tracked
above. No separate action item.
>
> Localized (2026-06-21, fresh-binary re-sweep). `qlc_pt:parse_transform/2`
> alone is ~170-350x C BEAM (5 clauses 3.26s vs 19ms; 10 clauses 8.5s vs 26ms;
> the ratio *rises* with clause count because qlc_pt's per-clause work grows).
> `eprof` over one transform attributes **57% of total time to a single BIF,
> `lists:member/2`** (the other ~40 functions are each <=1%). It is not an
> algorithmic regression: a controlled microbench shows DREAM's `lists:member/2`
> is *linear* but ~31x slower *per element* (~38ns vs ~1.2ns), so qlc_pt's
> repeated `lists:member` over growing var-accumulator lists compounds into the
> compile cliff. Same dispatch/BIF constant-factor residual, now with a named
> hot BIF -- a future perf push can target `lists:member/2` (and the equality
> path it leans on) specifically. Still NOT a qlc-engine bug; no new action item
> beyond the dispatch work above.

## Unsafe-JIT call observability guard

The live leaf-JIT gateways in the interpreter are an optimization boundary, not
a semantic boundary. `try_jit_local_leaf` and `try_jit_ext_leaf` step aside
whenever the call would need interpreter-owned observability state:

- per-process trace flags;
- `save_calls`;
- global call-profile sessions (`call_count`, `call_time`, `call_memory`); or
- interpreted-module breakpoints.

When any of those gates is active, the helpers return `NotCompiled` and the
canonical interpreter path records the call through `local_call_trace` or the
cross-module user-call fallback. This keeps native leaf execution from silently
skipping call-count profiling, trace events, `save_calls`, or breakpoints. The
static-BIF append path is separate: it calls `call_profile_enter` directly and
falls back through the canonical `CallExt` path for traced or `save_calls`
cases.

## Native mailbox awaits

`NativeOutcome::AwaitMailbox` suspends the calling BEAM process without
blocking its scheduler. The scheduler stores the watched references and
optional deadline on the process; slot entry then resolves a matching message,
a deadline, or an observable exit before executing more bytecode.

An unresolved first scan re-parks the process. That path must preserve both the
instruction offset and the active `DreamModule`: `Dispatcher::new` consumes the
saved module at slot entry, and an offset has no meaning without its module.
Saving only the offset makes a cross-module await resume against the process's
entry module. `mailbox_await::unresolved_await_resumes_in_the_module_that_issued_the_await`
pins this contract.

## v0.5 K1 -- blocking-I/O BIF trapping + reduction charging

- **`InterpError::Trapped { resume_ip }`.** A new dispatch outcome alongside
  `Yielded` / `WaitingForMessage`. After every synchronous `BifTable::dispatch`
  the dispatch loop checks `dreamvm_resources::async_bif::take_pending_trap()`;
  when set, the blocking I/O BIF (`gen_tcp`/`ssl` accept/recv/send) spawned its
  driver task + armed its result channel instead of `block_on`-ing, so the
  placeholder result is discarded and the process parks via `Trapped` at the
  post-call IP. Wired at the `CallExt`, `CallExtOnly`, `Apply`, and `ApplyLast`
  BIF-dispatch sites. The process parks in the distinct
  `ProcessStatus::TrapWaiting` state (not `Waiting`) -- the receive-wake paths
  all gate on `== Waiting`, so a message/signal/DOWN arriving mid-trap is
  delivered to the mailbox but does NOT prematurely wake the process; only the
  scheduler's `resume_completed_traps` exits trap-park. Adds a downward dep on
  `dreamvm-resources` (L7 -> L5). Convention:
  `docs/design/03-concurrency-run-loop.md`.
  - **Top-level bare trapping tail-call -- RESOLVED (Gate-3 item 4).** A trap
    from a top-level *bare* tail call -- a process whose last expression is a
    trapping BIF (`f(S) -> gen_tcp:recv(S, 0).`, `sync_tail(Fd) ->
    prim_file:sync(Fd).`) with an empty call stack and no caller frame to
    resume into -- previously returned `InterpError::UnsupportedInstruction {
    name: "trap_from_top_level_tail_call" }`. OTP compiles this site to a bare
    `call_ext_only` whose saved CP is the process-exit continuation: the BIF
    traps, reschedules, and the resume "returns" into that CP, terminating the
    process with the BIF's result. DREAM now mirrors that: the static-BIF Trap
    arm's empty-stack `None` case calls `trap_terminating_top_level`, which arms
    the `ProcessImpl::terminate_on_resume` one-shot and parks with
    `InterpError::Trapped`. On wake, `resume_completed_traps` writes the future's
    result into `x_regs[0]`; the next `Dispatcher::run` slot entry observes the
    flag (after the exception drain so an Err-resolved trap propagates instead),
    clears it, and returns `Ok(x_regs[0])` -- terminating with the trap result.
    The one-shot is checked once per slot entry, never in the hot loop. Covered
    by `crates/dreamvm/tests/top_level_trapping_tail_call.rs` (real
    `prim_file:sync/1` fixture, failing-first verified). The spawned-fun shape
    (`spawn(fun() -> io:format(...) end)`, the B-CT-TRAP report) reduces to THIS
    case: `erlang:spawn/1` decomposes the closure into a `SpawnIntent::Mfa`
    (`dreamvm-bif-erlang::bif_spawn_opt_2`), so the child runs the closure's
    generated function as an ordinary MFA with an empty call stack -- the same
    `trap_terminating_top_level` arm. Pinned by
    `crates/dreamvm/tests/spawned_fun_trapping_tail_call.rs` (drives the spawned
    CHILD to a `normal` exit through `spawn_monitor`).
  - **HO-BIF callback trapping tail-call -- RESOLVED (B-CT-TRAP follow-on).**
    A native higher-order BIF (`ets:foldl/3`, `lists:filtermap/2`, ...) returns
    `BifReturn::ApplyFunCall` and runs the closure body on its own preemptible
    slot, tracking the fold/map continuation in `Process.pending_apply_fun`
    (NOT a frame on the call stack). When the callback traps a blocking-I/O BIF,
    it resumes at `ip+1` with the body's own frame already unwound, so the
    closure's terminal `return` / tail-BIF-pop reaches the EMPTY-call-stack arm
    while the continuation still lives in `pending_apply_fun`. Pre-fix the
    `None` arms `Halt`ed the process after the FIRST trapping element,
    abandoning the rest of the fold -- `ets:foldl/3` over 3 rows with a trapping
    callback returned `1` where **C BEAM returns `3`** (a silent BEAM-compat
    divergence for any HO callback that traps). The fix funnels every
    empty-stack / sentinel-on-stack terminal through `return_terminal`:
    `pending_apply_fun` non-empty -> resume the HO continuation
    (`handle_sentinel_with_pending_apply_fun`); empty -> `Halt` a genuine
    top-level return. `trap_terminating_top_level` arms the
    `resume_via_sentinel_return` one-shot (not `terminate_on_resume`) when a
    continuation is pending, and the matching slot-entry one-shot runs
    `tail_return_step` -> `return_terminal` on wake. The
    `APPLY_FUN_RETURN_SENTINEL`-on-the-call-stack edge
    (`trap_terminating_sentinel`, re-pushing the sentinel for the wake) is
    handled symmetrically -- defensive for the closure-invocation path that
    leaves the sentinel framed rather than tracking it solely in
    `pending_apply_fun`. Differential (`= 3` vs C BEAM) + failing-first verified
    by `crates/dreamvm/tests/spawned_fun_trapping_tail_call.rs`.
  - **ETS fold cross-module closure `cur_module` restore -- RESOLVED
    (GAP-11, 2026-06-15).** The native `ets:foldl/3` / `foldr/3` dispatch
    arms (both `call_ext` non-tail and `call_ext_last` tail) returned
    `BifReturn::ApplyFunCall` WITHOUT pushing the caller's module onto
    `Process.ho_caller_modules`, and `handle_sentinel_with_pending_apply_fun`
    was gated NOT to restore the caller module for the `EtsFold` continuation
    -- unlike the lists/maps HO-BIF arms, which push-and-restore. When the
    fold closure switches modules (the dialyzer codeserver's
    `ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`,
    whose closure body is a `call_ext_only` TAIL call into `dict`), the fold
    completed with `cur_module` left on the callee (`dict`), then set
    `ip = resume_ip` (a caller-module offset) and decoded it against `dict` --
    a `dict` interpreter fault (`RegisterOutOfBounds Y(1)`), surfacing
    downstream as `{badrecord, ...}` / the atom `ok`. Invisible for
    same-module closures (`ets_foldl_receive_park_test` never switches
    `cur_module`); reproduces identically on BOTH flip states (dispatch logic,
    not GC); fires on the FIRST fold iteration (N=1). Fix: push
    `ho_caller_modules` at every ETS fold `ApplyFunCall` site (recording the
    module that owns `resume_ip`) and drop the `EtsFold` special-case so the
    sentinel handler restores `cur_module` uniformly -- which also keeps
    `ho_caller_modules` 1:1 with `pending_apply_fun`, the invariant the
    exception-unwind truncation (`raise_exception`) already assumed.
    Failing-first + differential vs OTP 29.0.1, green both flip states:
    `crates/dreamvm-interp/tests/ets_foldl_deep_acc.rs`.
  - **ETS fold tail-call resume routes to the closure entry -- RESOLVED
    (GAP-14, 2026-06-15).** The follow-on to GAP-11 on the SAME
    `ets:foldl(fun({K,V},D) -> dict:store(K,V,D) end, dict:new(), Table)`
    shape (the cur_module fix above was partial). The `call_ext_only` ETS
    HO-BIF dispatch arm hand-rolled the closure-entry frame handling instead
    of delegating to `ho_tail_apply_fun_call` (the shared helper the
    lists/maps tail arms use). It popped the `APPLY_FUN_RETURN_SENTINEL` that
    `setup_closure_entry` had JUST pushed and mistook it for the caller frame,
    setting `resume_ip = closure_entry_ip` and never re-pushing the sentinel.
    On fold completion the sentinel handler (`handle_sentinel_with_pending_apply_fun`,
    `BifReturn::Term` arm) set `ip = resume_ip`, jumping back to the closure
    ENTRY instead of the caller -- re-running the closure head
    (`is_tuple`/`test_arity` on the accumulator) -> `func_info` ->
    `function_clause`, or `dict`'s internals raising `{badrecord, ...}` /
    the atom `ok`. This is what crashed `dream dialyzer --build_plt` at
    `dialyzer_codeserver.erl:122` right after "Removing edges... done"
    (`ets_dict_to_dict/1` is a tail-called `ets:foldl`). The trigger is
    specifically the TAIL form: the IDENTICAL fold INLINE goes through the
    non-tail `call_ext` arm (always correct: `resume_ip = outer_resume_ip`)
    and passes. Fix: replace the hand-rolled arm with
    `self.ho_tail_apply_fun_call(cont)` -- it pops the sentinel, inspects the
    real caller frame below it to compute `resume_ip` (a real `return_ip` or
    `APPLY_FUN_TAIL_RETURN`), re-pushes the sentinel, and records the caller
    module on `ho_caller_modules`. Failing-first + differential vs OTP
    29.0.1, green both flip states:
    `crates/dreamvm-interp/tests/ets_foldl_tail_call_resume.rs`. Headline:
    `dream dialyzer --build_plt --apps erts` now COMPLETES and writes a
    valid classic PLT.
  - **`NifStartBifIntercept` trap path.** The intra-module `-nifs([...])`
    intercept (`op_nif_start_bif_intercept`, the local-call arm for a
    `-nifs`-declared function whose MFA resolves to a native BIF) threads
    `BifReturn::Trap` and `BifReturn::ApplyFunCall` the same way the
    `CallExtOnly` tail-BIF arms do: the opcode is a tail-return shape (the
    function entry stands in for the BIF), so on a trap it pops the caller
    frame, sets `resume_ip` to the caller's return address, and returns
    `InterpError::Trapped { resume_ip, future }` (or `ApplyFunRequested`).
    Pre-fix the Trap arm dropped the future and raised a synthetic
    `nif_intercept_trap_unsupported` exception -- a latent VM-crash for any
    async NIF-intercepted BIF reached via a local call (`prim_tty:read_nif/3`
    had this shape before its 2026-06-11 sync-read reshape). The bare
    top-level / sentinel-frame tail-call edges now route through
    `trap_terminating_top_level` / `trap_terminating_sentinel` like the
    `CallExtOnly` case above, so a NIF-intercepted trapping BIF tail-called
    under `apply_fun` or at the process top level parks + resumes instead of
    raising the synthetic exception.
- **Reduction charging (K3).** The BIF-dispatch sites now charge the BIF's
  declared `cost` (policy-scaled, the `#[bif]`-macro formula) -- previously a
  direct-dispatch BIF cost only its `CallExt` opcode's 1 reduction. The ETS
  fallback arm charges the `select`/`match` scan family proportional to the
  table's object count (`EtsRegistry::item_count_of`, B5).
- **Exact reduction observation.** Runtime-BIF dispatch carries the calling
  interpreter/JIT slot's live `SLOT_BUDGET - fcalls` spend as part of a typed
  caller snapshot. `statistics(exact_reductions)` adds that value to the VM's
  schedule-out total; ordinary `statistics(reductions)` intentionally reads
  only completed accounting boundaries, matching OTP's approximate/exact
  distinction. Both external-fun and ordinary CallExt intercept paths carry
  the same snapshot.

## v0.6 stacktrace materialisation + `get_stacktrace/0`

- **`ProcessImpl::caught_stacktrace: Term`** -- new field. Holds the
  stacktrace of the most recently caught exception, set by `raise_exception`
  at the same time the trace is written to X[2]. Initialised to `Nil` (empty
  list). Persists across catch boundaries so `erlang:get_stacktrace/0` can
  read it without needing X[2] (which is overwritten by BIF argument setup).

- **`erlang:get_stacktrace/0` intercept** -- `try_intercept_get_stacktrace`
  in `op_call_ext` and `op_call_ext_only`. Returns
  `process.caught_stacktrace`. The BIF was deprecated in OTP 18 and removed
  from the export surface in OTP 24 (`-removed`). DREAM intercepts it so
  legacy OTP preloaded code that still calls it in a catch handler gets the
  materialised list. Returns `[]` before any exception has been caught, per
  OTP's documented contract.

## v0.6 stacktrace fidelity -- `{file,line}` + `raise/3` verbatim

Two fidelity gaps closed (Audit round 2 / Observability). What is wired vs
residual:

- **`{file, File}, {line, Line}` location slots.** Exception frames now carry
  OTP-faithful source locations. The path: the loader parses the `.beam`
  `Line` chunk; `erly-beam-disasm` resolves each `line` opcode to a
  `SourceLocation`; IR lowering (`dreamvm-ir`) threads those into a sparse
  `DreamModule::line_map` (a `LineMap`: instruction-offset -> active
  `{file, line}`, one entry per `line` opcode, binary-searched at lookup);
  and `build_stacktrace_term`'s `prepend_file_line` prepends
  `[{file, F}, {line, L} | base_loc]` to each frame's Loc, in OTP
  `erts_build_mfa_item` order (file at the head, `utils.c:3437-3444`). The
  file name is the module source BASENAME -- OTP stores basenames in the line
  table's fname literals; for a `+deterministic` build whose `CInf` `source`
  is stripped, DREAM derives `<module>.erl` at lowering time, matching OTP's
  load-time derivation. The DREAM-only `[{ip, N}]` diagnostic survives ONLY
  as the fallback when a module has no `Line` chunk (`+slim`); a
  line-info-compiled module never shows it. RESIDUAL: per-statement
  precision, not per-IR-instruction -- governed by the `line` opcodes the OTP
  compiler emits, which is OTP-faithful, not a DREAM gap.

- **`erlang:raise/3` verbatim trace.** The supplied 3rd argument becomes the
  exception's stacktrace UNCHANGED. The `raw_raise` opcode (`op_raw_raise`,
  inline `erlang:raise/3` form) stashes X[2] on
  `Exception::provided_stacktrace`; the `bif_raise_3` BIF stashes its
  validated arg3 there. `raise_exception` returns that term -- capped at
  `backtrace_depth` (OTP floor of 1, `cap_provided_stacktrace`) -- on both
  the caught (X[2]) and uncaught (`captured_stack`) paths INSTEAD of rebuilding
  from the live stack, matching OTP `raise_3` storing the trace as
  `c_p->ftrace` (`bif.c:1634`). Wrappers that catch + re-raise with a doctored
  trace are preserved. The cap comes from the slot-scoped VM's
  `SpawnDefaultsStore`; two runtimes can therefore use different depths on the
  same host thread without sharing cached state. Tests:
  `fixture_stacktrace_carries_file_and_line` (file+line pinned to the
  OTP-29.0.1 oracle) and
  `fixture_raise_3_preserves_supplied_stacktrace_verbatim`, both over the real
  `stacktrace_fidelity.beam` fixture compiled with line info.
  `crates/dreamvm-interp/tests/raise_reraise.rs` additionally pins the
  *auto-generated* path: a deep compiled call chain raises, the trace is
  captured via `catch error:_:S`, then re-raised with `erlang:raise(error,
  undef, S)` and caught again -- the round-trip is byte-identical (`S2 =:=
  S`), and the captured head frames (`c/0` raising frame, `capture/0` try
  frame; the tail-called `deep/a/b` correctly elided) match OTP 29.0.1
  frame-for-frame. This refutes the GAP-R2 "raise/3 truncates the rethrown
  stack" hypothesis: raise/3 does not truncate; the single-frame rebar3
  crashdump came from the `{badfun, ...}` propagating uncaught past
  `rebar_core`'s `catch error:undef:Stack` clause (a badfun is not an undef),
  not from a raise/3 defect.

## v0.6 -- `bs_get_tail` fail-restore invariant (P0 HTTP/2)

`bs_get_tail` (`dispatch::binary::get_tail`) must NOT mutate the match-context
register. OTP's `bs_get_tail` (`erts/emulator/beam/emu/bs_instrs.tab`,
`bs_get_tail.execute`) builds the tail sub-bitstring from `sb->start..sb->end`
and writes ONLY `$Dst`; it never advances `sb->start` and never writes the
context register back. A failable sub-byte function-clause pattern
(`f(<<2#001:3, _/bitstring>>) -> ...; f(B) -> byte_size(B)`) lowers to
`bs_get_position` (save start) -> `bs_match` -> `bs_set_position` (restore start
on the fail label) -> `bs_get_tail`, and the fall-through clause then reads
`byte_size(Ctx)` on the SAME context register. OTP computes that as
`NBYTES(sb->end - sb->start)`, so the position must be left exactly where
`bs_set_position` restored it.

Two pitfalls combined into the original P0 (DREAM returned `{fallthrough,0}`
where OTP returns `{fallthrough,1}`, breaking every failable sub-byte clause --
notably hpax/HPACK HTTP/2 header decoding, which decoded zero headers):

1. The handler wrote the advanced context back to the source register (the
   flip-OFF mechanism).
2. Under the `unsafe-arena` flip (ADR 0009, default-ON), a boxed `Term` clone
   is a strong-count bump that SHARES the payload
   (`dreamvm-term::tagged::clone_word`) -- NON-ATOMIC `Rc<Boxed>` for a
   process-local box, atomic `Arc<Boxed>` for a shared box (arc-A per-box kind);
   there is no copy-on-write in
   `boxed_mut`. So advancing the context behind a `&mut` of an `eval_operand`
   clone mutated the *register's* context IN PLACE, corrupting it even without
   the write-back (the flip-ON mechanism).

Fix: `get_tail` takes an INDEPENDENT owned context via `Term::into_repr_owned`
(flip-ON: `boxed_take` deep-clones the still-shared payload; flip-OFF: moves
the sole-owned deep copy out), advances THAT, and writes only `$Dst`. The
source register is never borrowed mutably and never written. Verified
byte-for-byte against OTP 29.0.1 (fixture `bs_match_fail_restore`, dedicated
test `tests/bs_match_fail_restore.rs` + oracle entries) in BOTH flip states.

General invariant this exposes: any bs_* handler that obtains a context from
`eval_operand` and mutates it via `as_match_context_mut` is, under the flip,
mutating the register's shared context in place. For the commit-on-success
handlers (`get_binary2`, `get_integer2`, `skip_bits2`, the utf getters) that is
benign -- they WANT the advance committed and re-store the same value -- and
for `bs_match`'s fail path the compiler-emitted `bs_set_position` masks the
clone's in-place advance. Only `bs_get_tail`, where OTP advances nothing,
needed the independent-copy discipline.

## v0.6 Chain B -- call event hook

**`maybe_emit_call_trace` free function** -- inserted at the `CallExt` /
`CallExtOnly` BIF-dispatch site, the user-module cross-call path in
`op_call_ext`, AND the intra-module `op_call` path (local `call/2`, which a
`dbg:tpl` `local` pattern fires on -- the BEAM compiler emits intra-module
calls as `call`, not `call_ext`). Checks `Process::flags.trace_flags &
TRACE_CALLS`; if set, calls `dreamvm_bif_erlang::trace::call_trace_active` to
test the MFA against the `TRACE_REGISTRY`, then calls `emit_call_event_ms`,
returning a `CallTraceDecision`.

Free function shape (not a method on `Dispatcher`) to satisfy Rust's borrow
checker: the `CallExt` dispatch path borrows `self.proc_ctx` before calling
the hook, so the hook receives `ctx.table` and `current_pid` as separate
arguments.

**v0.6 observability O1 -- trace match-spec EVALUATION.** `maybe_emit_call_trace`
no longer fires unconditionally: it passes an evaluator closure to
`emit_call_event_ms` that compiles the stored trace match spec via
`dreamvm_ets::compile_trace_match_spec` and runs it (`MatchSpec::run_trace`)
against the call's argument list -- the shared ETS engine, exactly as OTP
shares `db_prog_match`. The interpreter is the sharing point because it is the
only layer that can see `dreamvm-ets` (L7) AND the L6 trace registry. The
returned `CallTraceDecision` gates the `call` event, appends a `{message, X}`
result as a 5th tuple element, toggles `F_TRACE_SILENT`, and -- when
`{return_trace}` / `{exception_trace}` fired -- arms a `ReturnTraceMark` on the
`ReturnFrame` the call pushes (`op_call` and the `op_call_ext` user-module
path). On `Return`, `op_return` reads the mark and emits
`{trace, Pid, return_from, {M,F,Arity}, RetVal}` (OTP `erts_trace_return`),
unless the process is in silent mode. Tail calls reuse the frame and so do not
arm per-iteration return traces -- the same limitation as OTP's
last-call-optimised return tracing (no CP is pushed). The
`exception_from`-on-raise half of `{exception_trace}` is LANDED: when the
traced call RAISES instead of returning, `raise_exception` stages an
`exception_from` event for every armed `ReturnTraceMark` it unwinds past (onto
`ProcessImpl::pending_exception_from`), which the dispatcher drains through
`emit_exception_from_event` -- `{trace, Pid, exception_from, {M,F,Arity},
{Class,Value}}` (OTP `erts_trace_exception`), also silent-gated. The differential
oracle is `dreamvm-sched/tests/trace_matchspec_oracle.rs` (real
`trace_matchspec.beam` run, OTP-29.0.1-probed sequences -- `return_from`,
`exception_from` caught + uncaught).

**v0.6 observability O4e -- `{caller}` + `{process_dump}` trace actions.**
The two O1-deferred trace match-spec actions, wired as SELF-reads at the
trace dispatch site (NOT cross-process snapshots -- confirmed against OTP
source). `maybe_emit_call_trace` takes a `TraceCallerContext` borrowing the
running `(cur_module, ip, call_stack)` and threads two pre-resolved terms
into `MatchEnv::with_trace_context`: `{caller}` -> the `{M,F,Arity}` of the
frame making the traced call (the running position, the DREAM analogue of
OTP's `c_p->stop[0]` return-address CP, `erl_db_util.c:2879`), or
`undefined`; `{process_dump}` -> the live backtrace binary built via
`build_backtrace_text`, the free function the `process_info(P, backtrace)`
self-intercept (O4b) now also calls -- ONE backtrace builder, two callers
(mirrors OTP's single stack-dump printer). The MFA + binary are pre-resolved
in the interpreter because `dreamvm-ets` cannot reach the call stack across
the layer boundary (the same reason `caller_pid` is pre-resolved for
`{self}`/`{node}`). Both forms are VALUE-producing (push a term, become the
`{message, _}` payload). Oracle: the O1 `trace_matchspec_oracle` gains
`{caller}` -> `{trace_matchspec, run_classify, 0}` (MFA exact) and
`{process_dump}` -> a non-empty binary naming the live frames (content-pinned
per the design's section-8 normalisation). Unblocks O5's `:dbg` smoke.

**Deferred call-event sites (with engineering reasons):**

- **`return_to` events**: hook at `Return` opcode; deferred (no forcing
  function -- the call hook alone unblocks `:dbg` call tracing).
- **`send` events**: hook at the `Send` opcode + `erlang:send/2` BIF;
  deferred (mailbox ordering constraints; needs careful placement).
- **`recv` events**: hook at `RemoveMessage`; deferred.
- **`spawn` events**: hook at `ProcessTable::spawn`; deferred (process-level,
  not interpreter-level; belongs in dreamvm-sched).
- **`exit` events**: hook at `exit_process`; deferred (process-level).
- **`gc` events**: hook around GC sweep; deferred (GC-layer concern).

OTP source: `erts/emulator/beam/erl_trace.c::erts_trace_call`.

## v0.7 -- native records (OTP 29 typed records, opcodes 186-191)

OTP 29 introduced *native records* (`-record #name{...}` /
`-export_record([...])`), a new boxed term type distinct from tuples, with six
dedicated opcodes. DREAM implements the full INTERPRETER path.

**Runtime shape.** `dreamvm_term::Boxed::NativeRecord` wraps a
`NativeRecord { module, name, is_exported, fields: Vec<(AtomIndex, Term)> }`. The
instance is **self-describing**: it carries the module + name + export flag + the
field values paired with their field-name atoms, in definition order. Every
observation EXCEPT construction -- field read, update-copy, pattern match,
`is_record`, accessibility -- answers from the instance alone with no registry
lookup (OTP reaches the definition through the instance's `record_definition`
pointer for the same reads; DREAM inlines the small slice each read needs). The
moving collector traces each field VALUE via
`arena_kernel::visit_boxed_interior_slots` / `tagged::deep_copy_boxed` (the field
atoms are immediates); records are ranked between tuples and maps in term order
(OTP `_DEF` tags), and `~p`-print as `#Module:Name{k = v,...}` in field order.

**Definitions.** Only `put_record` *creation* consults the record definition
(full field set, defaults, export flag, mandatory-field/`novalue` semantics). The
definitions live in the beam `"Recs"` chunk, decoded in `dreamvm-loader`
(`records.rs`, a minimal self-contained compact-term reader -- absent field = a
`u`-tag `0`, a default = an inline `i`/`a`-tag or a `z=4` literal) into
`dreamvm-ir` `RecordDef`s on each `DreamModule`. Defaults are converted under the
lowering `OffHeapScope`, so a module-owned default `Term` is the immortal
off-heap form -- safe to share into a process-heap record instance at creation
and never freed by a process GC (the arc-A discipline).

**Opcode arms** (`Dispatcher::op_*` in `lib.rs`): `is_any_native_record` (186),
`is_native_record` (187), `get_record_elements` (188), `put_record` (189, create
local/external + update), `is_record_accessible` (190), `get_record_field` (191).
Errors are OTP-faithful: `{badrecord, Term}`, `{badfield, {{M,N}, F}}`,
`{novalue, {{M,N}, F}}` (badfield priority over novalue on create). The
`erlang:is_record/1,2,3` BIFs (`dreamvm-bif-erlang`) were flipped from
always-false to the real record type-tests. The `Dispatcher::op_put_record` /
`op_get_record_field` success paths advance `ip += 1` like the guard family (a
record op that only branched on failure would loop on success).

**JIT.** The Cranelift JIT does not lower record opcodes; `unsupported_name`
rejects any record-bearing function so it stays interpreter-only (correctness
over speed). Pinned by `dreamvm-jit-cranelift/tests/equivalence.rs`
(`is_any_native_record_deopts_to_interpreter`).

**Validated** against OTP 29.0.1 by `tests/native_records.rs` over the real
`native_records.beam` fixture (create/read/update/match/`is_record`/errors + a
GC-survival case), in BOTH the default and `unsafe-arena` (moving-collector) GC
configs.

**Cross-MODULE external records (v0.7, LANDED).** An external `{Module, Name}`
id whose `Module` is a DIFFERENT loaded module now resolves against that
module's `RecordDef`s via the loaded-module table (`Dispatcher::resolve_loaded_module`,
reading `process.module_table` / the on-slot `ProcessBifCtx`). `put_record`
creation fills the foreign definition's defaults (e.g. a `z=100` field unset by
the caller), requires the record be exported (else `{badrecord, {M, N}}`), and
raises `{badfield, {{M, N}, F}}` against the foreign field set -- mirroring OTP
`erl_create_native_record` -> `erts_record_find_entry` (the global (module, name)
record registry keyed by the active code index; a module absent from the table
is `badrecord`, exactly OTP's NULL-entry path). Field reads / matches / updates
already worked cross-module (the instance is self-describing). Validated by
`crates/dreamvm-interp/tests/native_records_cross_module.rs` over a real
2-module fixture (`xrec_defs` defines + exports; `xrec_user` uses via
`#xrec_defs:vec{}`), byte-matching OTP 29.0.1.

**`term_to_binary` / `binary_to_term` (`RECORD_EXT`, tag 67; v0.7, LANDED).**
A native record now encodes to the OTP `RECORD_EXT` wire form and decodes back,
via `dreamvm-etf` (`conv.rs`: `ReprView::NativeRecord` -> `EtfTerm::NativeRecord`
and the reverse). `erly-etf`'s `write_native_record` / `decode_native_record`
carry the wire layout: tag, `u32` field count, `is_exported` byte, module atom,
name atom, field-name atoms in DEFINITION order, then the values in the same
order (`external.c` `enc_term` RECORD_DEF arm; the decode is self-describing and
needs no loaded definition -- `external.c:5236`). Byte-for-byte pinned against
OTP 29.0.1 in `native_records_cross_module.rs` (`to_bin` -> exact 38-byte
`RECORD_EXT`) plus a `dreamvm-etf` conv round-trip unit test. NOTE: `binary_to_term/1`
is a process BIF, so the cross-module fixture drives the decode through the
scheduler path (`run_scheduled`), not the single-process `Vm::call`.

**`phash2` of a record (v0.7, LANDED to the portable limit).** DREAM now folds
the record DEFINITION's `make_hash2` (`make_hash2` of the synthetic
`{module, name, is_exported, keys...}` tuple, keys in definition order) into the
instance hash via `UINT32_HASH_2(field_count, def_hash, HCONST_23)`, then hashes
the field values -- matching `erl_term_hashing.c`'s `RECORD_SUBTAG` arm. This is
OTP-wire-faithful for the PORTABLE record shapes: empty records and single-field
records byte-match OTP 29.0.1 (pinned in
`dreamvm-bif-erlang/tests/phash2_oracle.rs`). CAVEAT, verified against OTP
source: a record with TWO OR MORE fields is NOT a portable `phash2` value even
in OTP -- the instance stores its values in atom-TABLE-INDEX order
(`erts_cmp_flatmap_keys` returns `key_a - key_b` for two atoms, `erl_utils.h`),
which depends on runtime atom-interning order and drifts between VMs (reproduced
directly: a 500-atom perturbation flips `phash2(#r{a,m,z})`). DREAM instead
hashes multi-field values in a stable atom-NAME-sorted order, so DREAM's record
`phash2` is DETERMINISTIC where OTP's is not, and coincides with OTP whenever a
clean boot's index order equals name order. (A candidate upstream OTP issue: a
"portable" hash whose value depends on atom-table history.)

## v0.6 -- dynamic-apply interp intercepts

The `CallExt` / `CallExtOnly` path resolves runtime-state BIFs
(`erlang:system_info/1`, `memory`, `statistics`, the code-loading arms) and
-- `system_info/1`'s key surface in `dispatch::runtime_system_info` is
diffed key-complete against OTP 29.0.1 `erl_bif_info.c::system_info_1`,
including the build-identity keys `build_type`/`emu_type` (`opt`),
`emu_flavor` (`emu`), `driver_version` (`"3.3"`), and `nif_version`
(`"2.18"`) that `crashdump_viewer`/recon banners read --
the process-dictionary BIFs (`erlang:get/{0,1}`, `put/2`, `erase/{0,1}`,
`get_keys/{0,1}`) through interp-level intercepts that run *before* the
static `BifTable` lookup -- the registered bodies for these MFAs are stubs
(`nif_error(undefined)` for runtime-state; `error:dream_pdict_misroute` for
pdict) kept only for `is_builtin/3` / IR-lowering bookkeeping. The
**dynamic-apply** sites -- the `Apply` / `ApplyLast` opcodes, the call_fun
external-fun branch (`dispatch_call_fun_term`), and the `erlang:apply/2`
(`try_intercept_apply2`) + `erlang:apply/3` (`try_intercept_apply3`)
intercepts -- need the same treatment, because erl_eval routes every shell
call through apply.

- **`Dispatcher::dispatch_runtime_bif_for_apply`** routes the runtime-state
  family at all five sites (no `&mut self.process` needed).
- **`Dispatcher::dispatch_pdict_bif_for_apply`** is the `&mut self.process`
  sibling for the pdict family (`put` / `erase` mutate the dictionary). Both
  are checked before the static `BifTable` lookup at each site so they
  preempt the stub. Returns `None` for non-matching MFAs (fall through
  unchanged). The pdict ops never raise (any term is a valid key/value), so
  the helper returns `Option<Term>` rather than `Option<Result<...>>`.

The **native HO-BIF `apply_fun` path** -- an external `fun M:F/A` handed to a
*native* higher-order BIF (`lists:filtermap/2`, `lists:sort/2`, ...; the HO
BIFs in `HO_BIF_REGISTRY` DREAM serves without OTP's `lists.beam`) -- reaches
`ProcessImpl::apply_fun_inner` via the synchronous `BifProcess::apply_fun`.
That method's external-fun arm now applies the same precedence as the other
sites: **pdict** intercept (served directly against `self.pdict_*` -- `self`
*is* the live process here, so no `ProcessBifCtx` is needed), then the
**runtime-state** intercept (`dispatch_runtime_bif`), then the synchronous
**non-runtime CallExt families** the direct `op_call_ext` path threads --
**`persistent_term`** (`dreamvm_persistent_term::dispatch`), **`prim_file`/
`file`** (`dispatch_file_bif`), and **`code`** (`dispatch_code_bif`; reads its
args from `self.x_regs`, so the slice is splatted into the registers first) --
then the **`ProcessBifTable`** (threading the `ProcessBifCtx` so a
dynamically-applied `spawn` / `monitor` / `is_process_alive` / aggregated
ssl/inet/pg process BIF dispatches identically to a direct call -- ADR 0008),
then the native `BifTable`, then user-module dispatch (Gate-3 item 1). Before
the non-runtime families were swept here, a `fun code:is_loaded/1` /
`fun code:which/1` handed to `lists:filtermap/2` fell through to module
dispatch, autoloaded `code.beam`, and ran its `nif_error` stub (-> `undef`),
where C BEAM serves the code lookup. The async `code:soft_purge`/`purge`
orchestration lives in `try_intercept_code` (op_call_ext-only) and is not
reachable through a synchronous `apply_fun_inner`, so the sync arm is the
complete code surface here. `apply_fun_inner` is synchronous and returns
`Result<Term, Exception>`; the swept families are all synchronous (no trap / no
`ApplyFunCall`) and process BIFs do not trap (see the `op_call_ext` ProcessBif
arm), so `Trap` / `ApplyFunCall` are `unreachable!` here. Covered by
`interp_intercepts_via_higher_order_bif_apply_fun` (pdict + ProcessBif) and
`pdict_via_higher_order_bif_apply_fun` (code intercept) in
`dreamvm-sched/tests/erlang_runtime_bifs.rs`.

The `call_fun` opcode path (`dispatch_call_fun_term`) already carried the
runtime-state + pdict ordering; the gap was only the synchronous
`apply_fun_inner` path that native HO BIFs drive.

**`fun erlang:apply/{2,3}` invoked via `call_fun` / `call_fun2`.**
`erlang:apply/2` and `erlang:apply/3` are interpreter intercepts
(`try_intercept_apply2` / `try_intercept_apply3`), **not** registered
`BifTable` entries. The `call_fun` external-fun branch
(`dispatch_call_fun_term`) looked the MFA up in the `BifTable` first, so a
captured `fun erlang:apply/2` invoked as a variable fun (`F = fun
erlang:apply/2, F(Task, Args)` -> `call_fun2`) missed every registry, fell
through to module dispatch (no `erlang.beam` `apply/2` body), and raised
`error:{badfun, fun erlang:apply/2}`. `CallExt`/`CallExtOnly` already route
apply through `try_intercept_apply{2,3}`; the `call_fun` branch now does too
(non-tail, since `call_fun` returns to `ip+1`), reusing the same operand
layout (x0=Fun/M, x1=Args/F, [x2=Args] == the `call_fun` arg slots
`X[0..arity)`). This was the `rebar_parallel:pool(fun erlang:apply/2, ...)`
worker shape (each worker runs `WorkF(Task, WArgs)`). Covered by
`crates/dreamvm-interp/tests/parallel_pool_apply.rs` (the pool worker shape;
fails red with `{badfun, fun erlang:apply/2}` pre-fix). OTP source:
`bif.c` `apply_2` / `apply_3` are emulator-resolved, mirroring DREAM's
intercept precedence.

**Loader-path atom lowering:** `AtomTableLowerer` (the `code:*` / `apply_fun`
inline-load IR-lowering wrapper) overrides `try_lower_atom` to surface a
cap-exceeded / over-long atom in malformed user bytecode as a typed
`dreamvm_ir::IrError::AtomLowering` rather than panicking the VM
(resilience.md: degrade on malformed user input at a format boundary). Mirrors
the `dreamvm::TableLowerer` / `SchedAtomLowerer` overrides; the `lower()` call
sites already handle the `Result`. Covered by
`atom_table_lowerer_try_lower_atom_caps_to_typed_error`.

## What this crate is

The bytecode interpreter -- DREAM's sole execution backend for v0.1 through
v0.3. v0.1 is the simplest threaded interpreter: one process (the main OS
thread), no scheduler (single-process, synchronous dispatch loop), no GC
pressure (factorial fits in a small heap stub), and synchronous BIF dispatch
through `dreamvm-bif-erlang`'s registry. Reduction counting is present and
is now driven by a policy-generic cost model; with a single process there is
nothing to yield to, but the yield-check shape is present for v0.2 wiring.

v0.2 A1 introduced the `SchedulingPolicy` generic substrate: `ProcessImpl<P>`,
`Dispatcher<P>`, `LatencyPolicy`, `CostModel`, `YieldStrategy`, and `GcStrategy`
traits. The public `Process` type alias (`type Process = ProcessImpl<LatencyPolicy>`)
preserves the v0.1 surface unchanged; all downstream crates build without modification.

v0.2 B2 (`dreamvm-sched`) wires the scheduler return path at the yield-check
site. v0.4 adds a parallel execution path via `dreamvm-jit-cranelift`; the
interpreter stays as the fallback for un-JIT'd functions and unsupported opcodes.

## Scope

### SchedulingPolicy trait family

- **`pub trait SchedulingPolicy`** -- the per-pool scheduling policy. All
  associated constants are compile-time; no runtime state. Generic parameter
  for `ProcessImpl<P>` and `Dispatcher<P>`.

  Constants:
  - `SLOT_BUDGET: i32` -- initial reduction budget per slot. `LatencyPolicy`
    uses 4000, matching BEAM's `CONTEXT_REDS` (`erl_vm.h:53`).
  - `ALLOW_PREEMPTION: bool` -- when `false`, yield checks are dead code and
    the compiler removes them. `false` for cooperative/OS-thread pools.
  - `ALLOW_ASYNC_PREEMPT: bool` -- whether signal-based async preemption is
    active. `false` for throughput/cooperative pools.
  - `COST_MULTIPLIER_NUMERATOR: u32` / `COST_MULTIPLIER_DENOMINATOR: u32` --
    per-pool BIF cost scaling. `LatencyPolicy`: 1/1 (identity). Used by the
    `#[bif]` macro wrapper at v0.2 (A3). Denominator must be > 0.
  - `USE_OS_THREADS: bool` -- whether processes on this pool run on dedicated
    OS threads (1:1) rather than multiplexed (M:N).

  Associated types:
  - `type CostModel: CostModel` -- per-instruction cost lookup.
  - `type YieldStrategy: YieldStrategy` -- where to emit the yield check.
  - `type GcStrategy: GcStrategy` -- GC algorithm for this pool's processes
    (placeholder; full trait lands with `dreamvm-gc` at v0.2 A6).

- **`pub trait CostModel`** -- per-instruction cost. `fn cost(op: &Instruction) -> u32`.
  `StandardCost` (the v0.1 and `LatencyPolicy` impl) charges 1 reduction for
  most instructions, matching BEAM's uniform-cost model, with OTP-faithful
  zero-cost exceptions: type-test and comparison guards (`is_integer`,
  `is_eq_exact`, ...), the receive-loop pair (`LoopRec` / `LoopRecEnd`, which
  charge via the dispatch model instead), and `Deallocate`. `Deallocate` is
  zero-cost because OTP's standalone `deallocate` is `-no_prefetch` and never
  dispatches; OTP fuses it into `i_call_last` (one `DISPATCH_REL`, one
  reduction), so DREAM's lowered tail call (`Deallocate` + `CallOnly` /
  `CallExtOnly`) must cost one reduction, not two. `Allocate` stays at 1 (OTP's
  `allocate` IS dispatched). Per-BIF reduction cost is charged on top of the
  call opcode via the `#[bif]` annotation table (v0.5 K1).

- **`pub trait YieldStrategy`** -- yield predicate. `fn should_yield(fcalls: i32) -> bool`.
  - `AtCallBoundary`: yields when `fcalls <= 0`. Matches BEAM's cooperative
    preemption model (check at every call boundary).
  - `NoYield`: always returns `false`. Used by cooperative/OS-thread pools;
    the compiler removes the check entirely.

- **`pub trait GcStrategy`** -- GC strategy marker. No methods; placeholder
  until `dreamvm-gc` lands. `DefaultGc` is the concrete marker for
  `LatencyPolicy`. The `DefaultGc` name is a v0.2-A1 placeholder; it will be
  renamed to `GenerationalCopying` (matching the design doc) when `dreamvm-gc`
  (A6) lands the concrete impl.

### Concrete policies

- **`pub struct LatencyPolicy`** -- BEAM-compatible default. `SLOT_BUDGET = 4000`,
  `ALLOW_PREEMPTION = true`, `ALLOW_ASYNC_PREEMPT = true`,
  `COST_MULTIPLIER_NUMERATOR = 1`, `COST_MULTIPLIER_DENOMINATOR = 1`,
  `USE_OS_THREADS = false`, `CostModel = StandardCost`,
  `YieldStrategy = AtCallBoundary`, `GcStrategy = DefaultGc`.

  The monomorphized dispatcher for `LatencyPolicy` generates code identical to
  the v0.1 hand-written single-policy version: no vtable, no dynamic dispatch,
  all constants folded by the compiler.

### ProcessImpl and Process alias

- **`pub struct ProcessImpl<P: SchedulingPolicy>`** -- per-process interpreter
  state, generic over the pool's scheduling policy. Fields:
  - `x_regs: Vec<Term>` -- X-register file. `X_REG_COUNT = 1024` is the
    *logical* size (BEAM's register count, the max index any loader-validated
    opcode may name); it is the contract bound, not the allocation. `Vec<Term>`
    rather than `[Term; 1024]` because `Term` is not `Copy`.
    **Footprint (lazy allocation, 2026-06-14):** a fresh process allocates only
    `X_REG_INITIAL = 16` slots at `ProcessImpl::new` and grows on demand (capped
    at `X_REG_COUNT`) via `ProcessImpl::ensure_x`. This cut the ~8 kB-per-process
    eager allocation (1024 * 8 B) to 128 B -- saving `(1024 - 16) * 8 = 8064 B`
    per process -- which, after the BIF-table-clone fix (below), was the dominant
    remaining per-process heap allocation. The **register-file contract is
    unchanged**: a read of any index in `0..X_REG_COUNT` that was never written
    yields nil (the lazy bank's unallocated slots read nil exactly as the
    eager-1024 nil slots did), and a write to any such index succeeds, growing
    the bank if needed; only an index at or beyond `X_REG_COUNT` is
    `InterpError::RegisterOutOfBounds`. The grow is enforced centrally in the
    bounds-checked accessors (`eval_operand` / `peek_operand` reads return the
    shared nil sentinel past the bank, `store_register` calls `ensure_x`) plus
    the contiguous args/env splat sites (`set_args`, the closure / apply-fun
    layouts). **The `ensure_x` contract now covers every *dynamic* `x_regs`
    write/read site, not just the splat paths.** The right-size lane initially
    left a handful of raw-index sites that bypassed the grow: `op_make_fun3`'s
    destination write and `dispatch_call_fun_term`'s captured-env binding both
    did a raw `x_regs[idx] = ...` that panicked with an index-out-of-bounds once
    the bank was right-sized and bytecode named a register past the initial 16
    (in-VM `erlc` form compilation -- `compile_forms_probe` -- is the witness).
    Those writes now route through `store_register` / `ensure_x`; the dynamic
    fun/MFA reads at `X[arity]` / `X[arity+1]` in `call_fun` / `apply` go through
    the `read_x` helper (nil for a slot past the grown bank, mirroring the
    eager-1024 read). The remaining raw indexings are provably-low fixed indices
    (`X[0..3]` for results / catch-unwind / MFA) or slots the calling convention
    already wrote, so they cannot exceed the bank. The grow branch is *cold* --
    typical BEAM arities are single-digit
    and cross-call live values spill to the Y stack, so the working X set fits
    the initial 16; criterion under `--features unsafe-arena` shows no
    significant change on fib28 or list_walk (the hot writes hit low,
    already-allocated indices). The further OTP-faithful step (a
    scheduler-shared X array save/restored at context switch, OTP's
    `ErtsSchedulerData.x_reg_array` / `arg_reg`) remains available if the
    per-process residual ever dominates again. See
    `docs/perf/status.md`.
  - `bif_table: Option<Arc<BifTable>>` -- shared handle to the global BIF
    dispatch table, used by `BifProcess::apply_fun` for recursive dispatch from
    BIF code. **Shared, not per-process:** the scheduler holds ONE
    `Arc<BifTable>` and pre-seeds this field with an `Arc::clone` (refcount
    bump) before dispatch. Before 2026-06-14, `Dispatcher::new` instead did
    `Arc::new(bif_table.clone())`, deep-cloning the whole
    `(String, String, u32)`-keyed dispatch map (~126 kB of heap) PER PROCESS on
    its first slot -- the dominant per-process RSS component (~174 kB/proc ->
    ~11.5 kB/proc once fixed). The lazy deep-clone fallback survives ONLY on the
    single-call / test entry points that do not pre-seed.
  - `y_stack: Vec<Term>` -- Y-register stack backing buffer. `y_stack.len() >= y_top`
    always; slots in `y_stack[y_top..]` are *latent* (preserved across inner-catch
    shrink, used by outer-catch restoration). Only `y_stack[..y_top]` is logically
    live.
  - `y_top: usize` -- logical Y-stack depth (the watermark). `Allocate` increments
    `y_top` (and grows `y_stack` if needed). `Deallocate`, `Trim`, and
    `raise_exception` decrement `y_top` but never truncate `y_stack`, so data above
    the watermark is preserved for outer-catch frames. Y(idx) reads and writes are
    bounds-checked against `y_top`, not `y_stack.len()`. OTP analogue: BEAM's
    E-pointer advances on Deallocate without freeing memory above it; `y_top` mirrors
    that.
  - `call_stack: Vec<ReturnFrame>` -- call-return stack. Pushed on `Call`, popped
    on `Return`. `ReturnFrame` carries `{ return_ip, return_module, caller_y_top }`
    so a cross-module `Return` restores both the caller's module and its Y-frame
    watermark; Y-registers themselves live on `y_stack`.
  - `fcalls: i32` -- reduction counter. Initialised to `P::SLOT_BUDGET`. Decremented
    by `P::CostModel::cost(op)` per instruction. When `P::ALLOW_PREEMPTION = true`
    and `P::YieldStrategy::should_yield` returns `true`, the yield path fires (v0.2
    wires the scheduler return; at v0.1 execution continues with budget reset pending
    a scheduler).
  - `exception: Option<Exception>` -- pending exception set by
    `#[bif]`-generated wrappers via `set_exception`. The dispatch loop
    must `.take()` this field after every BIF wrapper call where the
    returned term `is_non_value()` is true. Without consumption, the
    next `set_exception` call will trip the `debug_assert` that guards
    against stale exceptions.
  - `ip: usize` -- instruction pointer into `DreamModule::instructions`.
  - `pid: Pid` -- process identity.
  - `fr_regs: Vec<f64>` -- floating-point register bank (`FR0..FRn`), held
    separate from `x_regs`/`y_stack`. Holds raw `f64` doubles, never boxed
    `Term`s. Populated by `fconv`/`fmove`-into-FR, read/written by the
    float-arith opcodes, drained to an X/Y register by `fmove`-from-FR.
    **Grow-on-demand**: a write to `FRn` grows the bank to `n + 1` slots; a
    fresh process (one that never runs float code) pays nothing. Transient
    (live only within a float-expression instruction sequence), so never a GC
    root and not snapshotted across yields. (v0.5 A3)
  - `_policy: PhantomData<P>` -- zero-sized marker; zero runtime cost.

  Methods:
  - `pub fn set_exception(&mut self, exc: Exception)` -- records a
    pending exception. Guarded by `debug_assert!(self.exception.is_none())`
    to detect dispatch-loop bugs where a prior exception was not consumed.
    Called by `#[bif]`-generated wrappers on the error and panic paths.
  - `pub fn charge_reductions(&mut self, cost: u32)` -- decrements
    `fcalls` by `cost` using saturating subtraction so `fcalls` stays
    within `i32` range under extreme BIF costs. The scheduler integration
    detects `fcalls <= 0` via `P::YieldStrategy::should_yield`.

  **B2 / dispatch-loop integration contract:** when a `#[bif]`-wrapped
  BIF is invoked and returns a term where `is_non_value()` is true, the
  dispatch loop must `.take()` `process.exception` and propagate it:

  ```text
  let result = some_bif_bif(process, args);
  if result.is_non_value() {
      let exc = process.exception.take()
          .expect("NON_VALUE implies exception was set");
      return Err(InterpError::Exception(exc));
  }
  ```

  Without this consumption, the next `set_exception` call from a
  subsequent BIF dispatch will trip the `debug_assert`, surfacing the
  bug immediately in debug builds.

- **`pub type Process = ProcessImpl<LatencyPolicy>`** -- the v0.1 public type
  alias. All existing code naming `Process` continues to compile unchanged.
  `Process::new(pid)` initialises `fcalls = 4000` (from `LatencyPolicy::SLOT_BUDGET`).

### Dispatcher

- **`pub struct Dispatcher<P: SchedulingPolicy>`** -- the per-pool bytecode
  dispatcher. Zero-sized at v0.1; holds `PhantomData<P>`. At v0.2 becomes the
  per-pool handle used by `dreamvm-sched`'s `Pool<P>`. Methods and impls:

  `pub fn new() -> Self` -- construct a dispatcher for policy `P`. Zero-cost;
  returns the zero-sized struct with a `PhantomData<P>` marker.

  `impl<P: SchedulingPolicy> Default for Dispatcher<P>` -- delegates to `new()`.

  `pub fn run(&self, process: &mut ProcessImpl<P>, module, bif_table, atom_interner) -> Result<Term, InterpError>`

  Delegates to `dispatch_loop::<P>` (the generic hot path). All policy knobs
  are compile-time constants; the compiler monomorphizes one body per pool.

### Entry points

- **`pub fn run(process: &mut Process, module, bif_table, atom_interner) -> Result<Term, InterpError>`**
  -- convenience entry using `LatencyPolicy`. Delegates to `dispatch_loop::<LatencyPolicy>`.
  Drives the inner loop until the top-level function returns normally or an unhandled
  exception propagates. Returns `X[0]` at top-level `Return`.

- **`pub fn call_function(module, function: AtomIndex, args, bif_table, atom_interner) -> Result<Term, InterpError>`**
  -- convenience entry using `LatencyPolicy`. Constructs a `Process`, loads args,
  sets IP to the named function's entry label, calls `run`. Returns
  `InterpError::FunctionNotFound` if `(name, arity)` is not exported.

- **`pub fn call_function_with_policy::<P: SchedulingPolicy>(module, function, args, bif_table, atom_interner) -> Result<Term, InterpError>`**
  -- policy-generic companion to `call_function`. Used by v0.2+ pools (`dreamvm-sched`'s
  `Pool<P>`) to invoke functions without going through the `LatencyPolicy`-fixed entry.

### Dispatch loop

The private `dispatch_loop::<P>` is the generic hot path:
1. Fetch: `module.instructions.get(process.ip)`.
2. Reduce: `process.fcalls -= P::CostModel::cost(instr) as i32` (saturating).
3. Yield check: `if P::ALLOW_PREEMPTION && P::YieldStrategy::should_yield(process.fcalls)`.
   When `ALLOW_PREEMPTION = false` the compiler removes the block. v0.2 scheduler
   return wires here.
4. Execute: `match instr { ... }` -- one arm per opcode.

### Per-opcode implementations

For the v0.1 opcode set (cross-reference `docs/crates/dreamvm-ir.md`):
- `Move { src, dst }` -- copy `src` value into `dst` register.
- `GcBif2 { fail, live, bif, a, b, dst }` -- synchronous BIF dispatch.
- `GcBif1 { fail, live, bif, a, dst }` -- 1-arg form.
- `Bif2 { fail, bif, a, b, dst }` -- non-GC 2-arg form.
- `Bif1 { fail, bif, a, dst }` -- non-GC 1-arg form.
- `IsEqExact { fail, a, b }` -- exact-equality guard.
- `IsGe { fail, a, b }` -- greater-or-equal guard.
- `IsInteger { fail, src }` -- type-test guard.
- `IsAtom { fail, src }` -- atom type-test guard.
- `SelectVal { src, fail, cases }` - case dispatch. Small or non-indexed
  tables scan linearly; large dense small-integer tables use the precomputed
  `DreamModule` direct index.
- `Call { arity, label }` -- push return frame, jump.
- `CallOnly { arity, label }` -- tail call: reuse frame, jump.
- `CallExt { arity, dest }` -- non-tail external BIF call. BIF dispatch is
  synchronous (no return frame is pushed); the result lands in `X[0]` and
  the IP advances to the next instruction. Only `Return` and `CallExtOnly`
  pop the call stack.
- `CallExtOnly { arity, dest }` -- tail external BIF call. After dispatch
  the result lands in `X[0]` and the call stack is popped (or, with an empty
  stack, the dispatch loop returns `X[0]` as the process's exit value).
- `Return` -- pop call stack or, with an empty stack, exit the loop with
  `X[0]` as the process's exit value.
- `Allocate { stack_need, live }` -- grow Y-register frame.
- `Deallocate { n }` -- release Y-register frame.
- `FuncInfo { module, function, arity }` -- no-op at v0.1.
- `Label { .. }` / `Line { .. }` -- metadata; advance IP.

The v0.2 process-model substrate added (per `dreamvm-ir` opcode growth):
`PutList`, `PutTuple`, `GetTupleElement`, `IsTaggedTuple`, `IsPid`, `Swap`,
`TestHeap`, `InitYregs`, `LoopRec`, `LoopRecEnd`, `RemoveMessage`, `Wait`,
and `Send`. All are plain expression-yielding opcodes: they read operands,
update state, and advance the IP. Only `Return` and `CallExtOnly` pop the
call stack; `Wait` parks the process via `InterpError::WaitingForMessage`
(the scheduler resumes it when a message arrives). This split is
load-bearing: pre-D1 the `Send` and `CallExt` arms incorrectly popped the
call stack on entry to the BIF dispatcher, which terminated entry processes
on their first send or BIF call -- see the `run_ring_*` integration tests
in `dreamvm-cli/tests/integration.rs` for the canonical regression.

### InterpError

- `Exception(Exception)` -- uncaught exception propagated to top.
- `UnsupportedInstruction { opcode, name }` -- unknown opcode or non-BIF
  external. Carries the numeric opcode and a `&'static str` name (the v0.3
  `String` form was replaced by this structured shape).
- `InstructionPointerOutOfRange { ip, module }` -- IP past the end of the
  instruction stream. The `module` field distinguishes "IP past the end of
  this module" from an IP/return-frame desync across a cross-module call.
- `InvalidLabel(Label)` -- branch or call to undefined label.
- `GuardFailedNoBranch` -- guard failed with `Label::NO_FAIL`.
- `RegisterOutOfBounds { reg }` -- out-of-bounds register access.
- `FunctionNotFound { name, arity }` -- `call_function` couldn't find entry.
- `WaitingForMessage { resume_ip }` -- process parked in a `receive`; the
  scheduler resumes it at `resume_ip` when a message arrives (v0.2/v0.3).
- `Yielded { resume_ip }` -- process yielded at a reduction boundary; the
  scheduler reschedules it at `resume_ip` on a later slot (v0.3).
- `WaitingForTimeout { resume_ip, timeout_ip, timeout_ms }` -- process parked
  in `receive ... after`; resumes at `resume_ip` on a message, or at
  `timeout_ip` when the armed timer fires (v0.5 A4). See `dreamvm-sched`'s
  park/unpark loop and `dreamvm-process`'s receive-timer surface.
- `Trapped { resume_ip, future }` -- a blocking-I/O BIF parked its caller; the
  scheduler drives the future and resumes the process at `resume_ip` when it
  resolves (v0.5 K1).
- `Hibernate { resume_ip, resume_args }` -- the process called
  `erlang:hibernate/{0,3}`; the scheduler reduces its memory and re-enters at
  `resume_ip` with `resume_args` on the next message.
- `ModuleNotLoaded { module, resume_ip }` -- a cross-module call targeted an
  unloaded module; the scheduler (or the inline `apply_fun` auto-load retry)
  loads it and re-dispatches at `resume_ip` (v0.5 D1b).
- `ApplyFunRequested { closure_entry_ip, resume_ip, cont }` -- a higher-order
  BIF needs the interpreter to invoke a closure; the dispatch driver runs the
  closure body and resumes the continuation `cont`.
- `ApplyFunSentinelHit { result }` -- the `apply_fun` return-stack barrier was
  reached; carries the closure's result value back to the driving BIF.

### DispatchStep

Canonical opcode handlers return `Result<DispatchStep, InterpError>`.
`DispatchStep` is the dispatch-loop control-flow signal: `Continue` (fetch the
next instruction), `Halt(term)` (the process exited with `term`), and the
park/reschedule variants (`Yield`, `Wait`, `WaitTimeout`, `Hibernate`,
`ModuleNotLoaded`) that `finalize_step` maps onto the matching `InterpError` so
the scheduler can park and resume the process. The residency-local
`dispatch_instr` wrapper converts the hot `Continue` case to `Ok(())` and uses a
private stop channel only for terminal `DispatchStep`s or `InterpError`s, so the
successful local opcode path does not materialise a `DispatchStep::Continue`.
The `APPLY_FUN_RETURN_SENTINEL` constant marks the return-stack barrier
`apply_fun` pushes so a closure body's final `Return` exits the nested dispatch
loop cleanly instead of falling through into the caller's bytecode.

### Exception propagation

When a BIF returns `Err(Exception)`, the opcode's `fail` label is checked:
non-zero branches there (guard failure); `Label(0)` (`Label::NO_FAIL`) means
no catch point and the exception propagates. At v0.1 there is no
`Try`/`TryCaseEnd` opcode; an uncaught exception unwinds and surfaces as
`Err(InterpError::Exception(_))` from `run`.

## Out of scope

### Out of domain

- **Process spawning, mailboxes, message passing** -- `dreamvm-process` and
  `dreamvm-mailbox` (v0.2). `dreamvm-interp` owns the single-process dispatch
  loop; multi-process lifecycle sits above it.
- **Scheduler and run queues** -- `dreamvm-sched` (v0.2). The reduction counter
  and yield-check shape exist but the scheduler that acts on a `Yield` return is
  not here.
- **Garbage collection** -- `dreamvm-gc` (v0.2). `dreamvm-interp` owns a `Heap`
  stub for v0.1; full generational copying and the allocator interface belong to
  `dreamvm-gc`.
- **Links, monitors, exit signals** -- `dreamvm-process` (v0.2+).
- **JIT execution** -- `dreamvm-jit-cranelift` (v0.4).
- **Hot reload / code versioning** -- `dreamvm-code-server` (v0.3+).

### Deferred (with engineering reason)

- **Reduction-count assertions** -- reduction charging is exercised by unit
  tests that drive a fixture/constructed IR and assert the `fcalls` delta
  (e.g. `bif_cost_is_charged_to_reductions`,
  `deallocate_is_zero_cost_so_tail_call_costs_one_reduction`), NOT by the
  differential oracle: `interp_oracle.toml` and its schema (`tests/oracle.rs`)
  carry no reduction field and assert only return values, exception class /
  reason, and scheduled execution. A reduction-delta oracle field remains a
  possible future addition; the cost model itself is implemented and tested.
- **Full per-instruction cost model** -- RESOLVED at K1. Per-BIF cost annotation
  landed with the `#[bif]` macro; ETS-scan charging is proportional to table size.
- **`HeapExhausted` error variant** -- RESOLVED at v0.2 A6. `dreamvm-gc`
  integration makes the heap failure path reachable.
- **Trap-and-resume scheduler interaction** -- RESOLVED at K1. `InterpError::Trapped`
  + `ProcessStatus::TrapWaiting` are the shipped shape; see v0.5 K1 section above.
- **Full BEAM opcode coverage** -- v0.6-IN. v0.1 implemented ~16 opcodes; the
  core opcode set grew through v0.5. Remaining BEAM opcodes (UTF match segments,
  `bs_get_float2`, etc.) land when a fixture forces them; each needs an IR
  variant, a fixture, and a differential oracle.
- **Y-stack snapshot in `CatchFrame`** -- shipped: `CatchFrame { y_stack_depth }`
  records the `y_top` watermark at catch-push time. `raise_exception` restores
  `y_top` to that value rather than truncating `y_stack`, so data above the
  watermark is preserved for outer-catch handlers. See the `y_top` / `y_stack`
  field docs above.
- **`ThroughputPolicy` and additional concrete policies** (v0.2+) -- the generic
  substrate is in place. `ThroughputPolicy`, `CooperativePolicy`, and
  `OsThreadPolicy` land when there is a real pool consumer to validate them.
  *Engineering reason:* monomorphizing before a second consumer exists produces
  dead generic code with no correctness signal.
- **`GcStrategy` trait methods** (v0.2 A6) -- currently a marker trait with no
  methods. Full GC hook methods land alongside `dreamvm-gc`. *Engineering reason:*
  trait methods without an implementation backing them add noise.
- **v0.5 Z3 differential-oracle coverage pass.** `interp_oracle.toml` gained
  entries for the merged binary/float surface: `bin_match` `ws_header/1` (WS
  frame-header sub-byte field extraction) + `skip_first/1` (the `skip` bs_match
  command); `bin_construct` `float16/1` (16-bit float, arg-driven so the runtime
  f64->f16 path runs) + `float16_little` / `float64_little` + `utf16` / `utf32`;
  `float_arith` `bignum_fconv_roundtrip/1` + `bignum_fconv_arith/1` (fconv on a
  >i64 bignum operand). **Two scope boundaries:** (1) utf8/float SEGMENT
  *matching* (`bs_get_utf8` / `bs_get_float2`) is NOT covered -- A1 deliberately
  did not model those standalone opcodes (the `bs_match` command set is
  integer/binary/=:=/skip/get_tail in `dreamvm-ir`); adding them is A-tier
  feature work, not an oracle entry. (2) **f16 round-to-nearest-even (H1):
  RESOLVED.** `dreamvm-term::binary_builder::f64_to_f16_bits` now rounds to
  nearest-even, so the tie cases match OTP exactly (`float16(1)` -> `<<60,0>>`,
  `float16(3)` -> `<<60,2>>`). The former `known_divergence` xfail marker on the
  `float16` oracle entry was removed when the RNE fix landed; the entry is now a
  normal passing match against OTP's value (ADR 0008).

## Definition of done (v0.1)

- `Process`, `InterpError` types defined and public. (done)
- `run()` executes the factorial IR: `fact(20)` returns
  `Term::Int(2432902008176640000)`. (done)
- All five v0.1 fixture modules exercised. (done)
- All v0.1 opcode arms covered by real-fixture tests. (done)
- Exception path tested. (done)
- Reduction counter decrements on the factorial path. (done)
- `InterpError` variant coverage. (done)
- Scope doc bumped to `Status: ready`. (done)

## Definition of done (v0.2 A1 substrate)

- `SchedulingPolicy`, `CostModel`, `YieldStrategy`, `GcStrategy` traits defined
  and public. (done)
- `LatencyPolicy` impl with BEAM-default values: `SLOT_BUDGET = 4000`,
  `ALLOW_PREEMPTION = true`, `ALLOW_ASYNC_PREEMPT = true`,
  `COST_MULTIPLIER_NUMERATOR = 1`, `COST_MULTIPLIER_DENOMINATOR = 1`,
  `USE_OS_THREADS = false`. (done)
- `ProcessImpl<P>` generic with `_policy: PhantomData<P>`. (done)
- `type Process = ProcessImpl<LatencyPolicy>` alias -- v0.1 public surface
  preserved; downstream crates build unchanged. (done)
- `Dispatcher<P>` struct with `run` method delegating to `dispatch_loop::<P>`. (done)
- `call_function_with_policy::<P>` generic entry alongside `call_function`
  (`LatencyPolicy`-fixed convenience). (done)
- `dispatch_loop::<P>` generic hot path with policy-parameterized cost and
  yield-check sites. (done)
- v0.1 differential oracle remains green (10 entries). (done)
- `just preflight` clean. (done)
- Scope doc updated; `Status: ready`. (done)

## Performance budget

These were the v0.1/v0.2 A1 design targets; they are aspirational reference
points, not measured-and-pinned budgets. The `criterion` harness under
`crates/dreamvm-interp/benches/dispatch.rs` exists for tracking dispatch
throughput, but the named figures below have not been re-measured per release
and should not be cited as guarantees. The cross-VM perf parity bar for v0.6
lives in `docs/design/02-roadmap.md` and the bench crate, not here.

- **Dispatch overhead per instruction:** <50ns (x86-64, modern Linux) -- target.
- **Factorial(20) end-to-end:** <500us -- target.
- **Function call overhead (CallOnly path):** <100ns per tail call -- target.

### Cross-module call resolution -- O(1) per-module index (landed)

Every cross-module call (`call_ext`, `call_ext_only`, `apply`, `apply_last`,
and the by-name dispatch helpers `find_function_entry_ip` /
`call_function_with_policy`) resolves a target `(name, arity)` to its entry
instruction offset. The original path scanned the target module's function
list -- `functions.iter().find(name && arity)` then a `label_offsets` probe --
which is **O(functions) on every call into the module**. A module-load /
cross-module-call storm (rebar3 `version`, Elixir/iex boot) makes that scan the
dominant per-call cost on large OTP stdlib modules (gen_server, supervisor,
code_server: dozens to ~200 functions). The intra-module `op_call` (fib) path
is unaffected -- this is the *cross-module* lever, complementary to the
`Term`-representation / `cur_module`-Arc work that targets fib (see
`docs/perf/status.md`).

`DreamModule::resolve_function` (in `dreamvm-ir`) replaces the scan with a
lazily-built `(name, arity) -> entry_ip` cache: the first call into a module
builds the index (O(n), paid once), every later call is a single hash probe.
The cache is derived purely from `functions` + `label_offsets` (both immutable
after lowering), so it can never go stale and needs no maintenance at the
struct-literal construction sites; it is held behind a `OnceLock` and built on
first lookup. Behaviour is identical to the scan it replaces (first-wins on
duplicate `(name, arity)`, same `Iterator::find` semantics) -- only the
per-call cost changes. OTP gets this for free (the C BEAM bakes the
export-table pointer into the call site at load time); DREAM keeps
module-local IPs, so it pays the first-call build then matches OTP's O(1)
per-call cost thereafter.

**Measured** (`cargo bench -p dreamvm-interp --bench dispatch -- call_resolution`,
200-function module, resolving the last function -- the scan's worst case):
~166.6 ns/call (scan) -> ~16.6 ns/call (cache), a **~10x reduction**. The scan
cost scales with module size while the cache is flat, so the win grows with
larger modules; the scan's average case over uniform targets is N/2 (~83 ns
here), still ~5x. The unconditional per-call `target_module` / `target_function`
`AtomIndex` clones in `op_call_ext` / `op_call_ext_only` were also deferred to
the not-dispatched (autoload / undef) path -- the dispatched fast path now pays
no clone.

### Static `erlang:++/2` call_ext fast path (landed)

OTP emits ordinary list append as `call_ext erlang:++/2`, not as the
pre-resolved `bif2` / `gc_bif` opcode shape. DREAM already caches the static
`BifRef` on the `ExtFunc`, but the shared `dispatch_resolved_mfa` path still
walked the generic intercept chain first. On the `callext_bif` row that meant
every iteration paid for module/function string checks and the
`try_intercept_runtime_bif` argument collection before dispatching a known
static BIF.

`dispatch_resolved_mfa` now lets statically-safe `erlang:++/2` call sites jump
directly from the cached `BifRef` to the static-BIF helper. The helper still
runs call-count/time/memory hooks, emits call trace when the process is traced,
charges declared and post-hoc reductions, and preserves the existing
tail/trap/apply-fun handling. For this one MFA it now calls
`dreamvm_bif_erlang::dispatch_append_op_direct`, which preserves panic
isolation while bypassing `BifTable::dispatch`. Other static BIFs continue
through the generic BIF table. The early path is disabled while a debugger or
interpreted module breakpoint is active, so diagnostic reroutes keep the
conservative generic chain.

Measured on the dev host with interleaved release binaries
(`docs/perf/runs/callext-bif-fastpath-2026-07-07.md`):
`callext_bif_loop:run/2` median 1335ms -> 913ms. The adjacent user-module
`callext` row stayed neutral at 222ms median. The full throughput oracle moved
`callext_bif` ratio 40.29x -> 27.16x.

Follow-up direct append dispatch measurement
(`docs/perf/runs/callext-bif-direct-append-2026-07-07.md`):
`callext_bif_loop:run/2` moved 965.3ms -> 913.8ms on frame-pointer release
binaries, and the full throughput ratio moved 27.46x -> 24.67x. The post-fix
profile no longer shows `BifTable::dispatch` in the hot list for this row.

Follow-up call-profile gate measurement
(`docs/perf/runs/callext-profile-gates-2026-07-07.md`): the existing local-call,
apply-intercept, static-BIF, and direct append call-profile hooks now use the
combined `trace::call_profile_enter` helper, so the default no-profile path
probes call-count, call-time, and call-memory activity through one slot-scoped
registry borrow. `call_count` remains process-trace independent; `call_time`
and `call_memory` still require per-process `TRACE_CALLS`. Focused release A/B
moved `callext_bif_loop:run/2` 941.7ms -> 820.8ms. The follow-up full
throughput oracle matched OTP and moved `callext_bif` to 23.37x.

Follow-up direct append single-walk measurement
(`docs/perf/runs/callext-bif-single-walk-2026-07-07.md`): direct append now
borrows `X[0]` / `X[1]`, builds trace/error argument arrays only when needed,
and receives the raw `len(arg1) / 32` cost from the append walk itself. This
removes the generic cost-function walk and the unconditional two-term arg array
from the default no-trace success path. Focused release A/B moved
`callext_bif_loop:run/2` 785.2ms -> 744.0ms. The integrated main throughput
oracle matched OTP and reported `callext_bif` at 22.23x.

Follow-up direct `CallExt` append opcode measurement
(`docs/perf/runs/callext-bif-op-fastpath-2026-07-07.md`): the non-tail
`CallExt` opcode now recognizes the static `erlang:++/2` BIF immediately after
the `save_calls` hook and before entering the shared MFA-resolution funnel. The
fast path uses the same breakpoint/debugger gate as the generic static-BIF
preemption, keeps a `CaughtDispatch` guard over the direct append dispatch, and
then reuses the direct append trace, profile, reduction, and exception path.
Focused release A/B moved `callext_bif_loop:run/2` 761.7ms -> 717.7ms. The
branch full throughput oracle matched OTP and reported `callext_bif` at 20.92x.
The integrated main throughput oracle matched OTP and reported `callext_bif`
at 21.52x.

Follow-up nil-RHS append fast-lane measurement
(`docs/perf/runs/callext-bif-nil-rhs-append-2026-07-07.md`): the direct append
helper now reports `KeepLeft` when RHS is nil and the LHS validates as a
proper list. The non-tail `CallExt` append path charges the scaled raw append
cost and advances without assigning `X[0]`, matching OTP's nil-RHS append
fast lane while avoiding the copy/allocation work. Focused release A/B moved
`callext_bif_loop:run/2` 714.5ms -> 618.4ms. The integrated main throughput
oracle matched OTP and reported `callext_bif` at 17.91x.

### Large `select_val` dense-int dispatch (landed)

`op_select_val` keeps the original linear scan for small tables and for
non-indexed case shapes. `DreamModule` now precomputes a compact direct index
only when a `select_val` table has at least 16 cases, every case value is a
small integer, and the integer span is bounded. The direct index stores the
first label for each value, so malformed bytecode with duplicate case values
keeps the same first-match behavior as the linear scan.

Generic `HashMap<Term, Label>` indexing was measured and rejected: hashing a
full `Term` was slower than scanning 64 small integers. The landed shape uses a
per-module slot vector from instruction offset to compact dense-int index, so
the large-table path pays array indexing rather than hashing.

**Measured** (`cargo bench -p dreamvm-interp --features unsafe-arena --bench
dispatch select_val_64_cases -- --sample-size 20`, 1000 selections per
iteration, 64 cases): hit-last improved from ~479 us to ~300 us, miss improved
from ~509 us to ~339 us. Small-table dispatch rows stayed noise-bound on
repeat (`factorial20` ~32.7 us, `factorial5` ~47.3 us, `list_walk` no
significant change; `fib28` was within about 1% of the pre-change baseline on
the repeat run).

### Intra-module throughput -- cons-spine clone elimination (landed)

The post-O(1)-call re-probe (`docs/process/rebar3-empirical-investigation.md`)
named intra-module opcode throughput as the next dominant lever and profiled
two sub-levers. One landed:

- **`term_to_vec` no-clone walk (landed).** `dreamvm-bif-lists`'s
  `term_to_vec` helper -- the spine-to-`Vec` collector behind ~30 list BIFs
  (`append/2`, `flatten`, `keysort`, `usort`, the `key`/`sort`/`search`
  families) -- used to clone the entire cons spine up front
  (`let mut cur: Term = list.clone()`, O(n) cons-cell allocations) and then
  destructure the clones. It now walks the spine by *borrow* via `view()`,
  cloning only each head element into the returned `Vec`; the intermediate
  spine allocation is gone. Isolated microbench (10k-element list,
  `std::time`): **~2.4x** (10.9 -> 4.5 ns/elem). Behaviour is identical -- the
  returned `Vec` owns the same cloned elements; the lists-BIF + full workspace
  suites stay green. `reverse/1`, `reverse/2`, and `append/1` already took
  `Term` by value and consumed via `into_repr_owned`, so they carried no spine
  clone to remove.

- **`eval_operand` bounds-check (investigated, kept safe).** The per-read
  `idx < x_regs.len()` check is *not* the lever: a safe `.get()`-fusion
  rewrite measured ~0% (within noise) on the dispatch (factorial) and fib(25)
  benches -- LLVM already elides the redundant index panic-check. An `unsafe
  get_unchecked` path cannot meet ADR 0009's >=20%-on-a-realistic-workload bar
  (the safe fusion proved removing the remaining single, well-predicted compare
  buys nothing), so the bounds check stays safe. The residual intra-module gap
  is the 457-arm dispatch `match` plus per-opcode `Term::clone`, not the
  operand read.

- **The `unsafe-arena` (C4 copying-collector) flip fib regression is FIXED;
  the flip ships DEFAULT-ON (C14).** It was never a layout effect. The fib
  regression (call-bound no-cons recursion, the `Vm::call` -> scheduler-free
  `dispatch_loop` path) was root-caused in C14 (`docs/design/
  c4-copying-collector.md` 9.11.17) to a per-instruction `std::env::var_os`
  lookup compiled into `op_select_val`'s `DREAMVM_GC_LEAK_POISON` diagnostic
  under the flip. fib's clause selection lowers to `select_val` (2.69M times on
  fib(30)), and the env-table lock+scan ran on every one. C13's whole-function
  asm study (which measured `Dispatcher::run`'s OWN +2.7% size and concluded
  "irreducible layout") missed it because LLVM had OUTLINED `op_select_val`,
  where the executed cost lived (431 -> 1375 bytes, 3 -> 14 callqs flip-ON).
  **Fix:** cache the env check once into a `OnceLock<bool>`
  (`leak_poison_enabled()`) -- per-call cost drops from an env-table scan to a
  relaxed atomic load. fib flip-ON is now at parity / faster than flip-OFF.
  A separate **hot/cold dispatch split** (`dispatch_instr` handles the ~19-op
  fib+sieve hot set inline; `dispatch_cold` `#[cold] #[inline(never)]` holds the
  ~105 rare opcodes) shrank the hot loop 70KB -> 8.7KB for a ~8-12% absolute
  compute-bound win on both flip states, and was the instrument that localised
  the bug. The sieve win (~14-41x) is preserved.

### Per-opcode clone elimination -- borrow read-only operands (landed)

The flagged next lever after `term_to_vec`: the read-only and element-extract
opcode families called `eval_operand`, which *clones* the source `Term`, then
only read it (a guard test / comparison) or extracted one element and dropped
the clone. `Term::clone` on an immediate is a free word copy, but on a BOXED
term it is an `Arc` bump (flip-ON) or a deep copy (flip-OFF), and on a CONS it
is a full O(spine) rebuild under the default collector -- so the clone was pure
waste wherever the value was only inspected or partially extracted.

A new borrow-reader, **`peek_operand(op, process) -> Result<&Term, _>`** (the
read-only sibling of `eval_operand`, same `RegisterOutOfBounds` failure
semantics, zero clone), replaced the clone at every such site. The predicate /
extracted element is computed while the borrow is live, then released before any
`&mut process` advance/branch/store -- so behaviour is bit-identical, only the
clone is gone. Converted sites:

- **Type-test / comparison guards (`dispatch/guards.rs`):** every guard --
  `is_eq_exact` / `is_ne_exact` / `is_eq` / `is_ne` / `is_ge` / `is_lt`,
  `is_integer` / `is_atom` / `is_pid` / `is_list` / `is_nil` /
  `is_nonempty_list` / `is_map` / `is_tuple` / `is_float` / `is_number` /
  `is_reference` / `is_port` / `is_binary` / `is_bitstring` / `is_function` /
  `is_boolean`, `is_tagged_tuple`, `test_arity`. All read-only: compute a bool,
  branch, drop.
- **`select_val` / `select_tuple_arity` / `is_function2` scrutinees
  (`lib.rs`):** the scrutinee is compared against the case literals (or read for
  its tuple arity / fun arity) and never stored.
- **Element extractors (`dispatch/data.rs`):** `get_tuple_element`, `get_hd`,
  `get_tl`, `get_list` borrowed the container and clone out *only* the selected
  element(s). Previously they cloned the WHOLE container via `eval_operand`
  (`get_list` on an N-element list = an O(N) spine rebuild) and then cloned the
  head/tail/element out of that clone. The cold shape-mismatch (badmatch) arm
  still clones the term to build the reason, which is correct -- that path is an
  error raise, not the hot path.

**Measured** (`cargo bench -p dreamvm-interp --bench dispatch`, before vs after
on the same machine; new `fib` + `list_walk` benches added for the lever):
`list_walk:sum_built(2000)` (cons-destructure + list guards per fold step)
**-22.2%** (65.0 -> 50.5 ms); `fib(28)` (call/recursion + `is_integer` +
`is_ge` per step) **-11.0%** (97.1 -> 86.4 ms); `factorial(20)` (is_ge /
is_eq_exact guards) **-3.7%** (28.8 -> 27.9 us). All statistically significant
(p < 0.05). Full interp + bytecode-execution + differential-oracle suites stay
green (zero behaviour change).

**Kept as-is (no-win or move-not-borrow):**

- **`op_move`** clones because `move` genuinely *duplicates* a term into a
  second register (`move X0, X1` leaves X0 intact) -- a real move/copy, not a
  borrow-able read.
- **`op_badmatch`** consumes its operand into the raised exception (a move into
  the error value); the path is cold (error raise) regardless.
- **The generic `gc_bif2` / `bif2` fallback** builds `[av, bv]` of OWNED terms
  for `bif_table.dispatch(&[Term])` -- the BIF needs owned args (it may store
  them / build results from them), and the small-integer arith fast path already
  bypasses this clone on the fib/sieve arithmetic hot path. Borrowing here would
  need a `&[&Term]` dispatch ABI for an unclear win; not the lever.

### Local hot-guard branching (landed)

The residency-local dispatch loop originally kept only the trivial
straight-line opcodes (`Label`, `Line`, `Move`, `Allocate`, `Deallocate`,
`TestHeap`) fully local. Type-test and comparison guards still crossed
`with_canonical_state`, flushing the loop-local `ip` / `fcalls` into
`ProcessImpl`, calling the shared guard helper, and reloading the fields after
every guard. The post-append `callext_bif` profile showed that bridge plus the
exact comparison helpers and `Term::eq` / `Term::cmp` were still visible on the
hot path.

The hot guard opcodes now branch through the loop-local `ip` directly:
`IsEqExact`, `IsNeExact`, `IsGe`, `IsLt`, `IsInteger`, `IsNil`, and
`IsNonemptyList`. They preserve the same `Label::NO_FAIL` and
`RegisterOutOfBounds` behavior by flushing `process.ip` to the guard site before
returning an error. Successful fallthrough and branch paths stay local.

For exact and arithmetic comparisons, the helpers first compare raw small ints
when both operands are small integers, then fall back to the existing `Term`
APIs for bignums, floats, mixed numeric terms, boxed terms, and structural
equality. This deliberately avoids tag-bit or layout assumptions so v0.8
remains free to change the public `Term` representation.

Measured in `docs/perf/runs/callext-bif-guard-local-2026-07-07.md`: focused
release A/B on `callext_bif_loop:run/2` moved 608.5ms -> 559.0ms, while
adjacent `fib`, `sieve`, and `jit_callext` smokes were neutral or positive. The
integrated throughput oracle matched OTP and reported `callext_bif` at 16.81x.
The fresh residual profile no longer shows exact guard helpers or `Term::eq` /
`Term::cmp` in the top self-time list; the remaining cost is generic dispatch,
`DispatchStep` drop glue, `tagged::view`, direct append dispatch,
`store_register`, residual `Term` drop/clone, `op_gc_bif2`, and the remaining
trace/TLS gates.

### Hot continue return channel (landed)

After local hot-guard branching, the residual `callext_bif` profile still showed
`DispatchStep` drop glue near the top of self time. The successful local opcode
path now returns `Ok(())` from `dispatch_instr` instead of constructing
`DispatchStep::Continue` for every local instruction and dropping it in the loop
match.

Terminal steps and errors remain explicit: canonical handlers still produce
`DispatchStep`, `with_canonical_dispatch` maps `Continue` to `Ok(())`, and all
non-continue outcomes leave through a private `DispatchStop` channel. The run
loop keeps the old boundary rules: terminal steps flush loop-local `ip` and
`fcalls` before `finalize_step`; exceptions flush before `raise_exception`;
`ApplyFunRequested` preserves the handler-owned `process.ip`; and generic errors
leave handler-owned `process.ip` intact. Line-breakpoint delivery uses the same
terminal-step route, so breakpoint wait/resume semantics stay aligned with the
old `Ok(step)` path.

Measured in
`docs/perf/runs/callext-bif-dispatch-continue-2026-07-07.md`: focused release
A/B on `callext_bif_loop:run/2` moved 546.4ms -> 531.9ms at 5M iterations and
1.104s -> 1.054s at 10M iterations. Same-run profiles moved
`drop_in_place<DispatchStep>` from 10.16% self time to 1.05%. Adjacent
`jit_callext` was neutral, `sieve` was positive, and `fib` had a small noisy
negative consistent with code-layout sensitivity. The branch throughput oracle
matched OTP and reported `callext_bif` at 15.51x.

Residuals after this lane: generic dispatch in `Dispatcher<P>::run_slot`,
`tagged::view`, `store_register`, `op_gc_bif2`, residual `Term` drop/clone,
direct append dispatch, and the remaining trace/TLS gates.

### Static append local-state split (landed)

After the hot continue return-channel split, the `callext_bif` row still paid
the canonical-state bridge around every non-tail static `erlang:++/2`
`CallExt`. That bridge flushes loop-local `ip` and `fcalls` into
`ProcessImpl`, calls the canonical handler, then reloads them after the helper
charges reductions and advances the instruction pointer.

The untraced, no-`save_calls` static append path now stays on the loop-local
state directly. It still uses the same debugger and breakpoint gate, caught
dispatch guard, dispatch trace marker, call-count profile entry, direct append
helper, scaled reduction charge, and BIF-frame exception wrapping. The
observable paths that need canonical state remain on the old handler:
debugger, breakpoint, tracing, `save_calls`, dynamic BIF, process-BIF,
user-module, and autoload.

Measured in
`docs/perf/runs/callext-bif-append-local-2026-07-07.md`: focused release A/B on
`callext_bif_loop:run/2` moved 516.6ms -> 474.0ms at 5M iterations and 1.016s
-> 949.7ms at 10M iterations. Adjacent `fib`, `jit_callext`, and `sieve`
smokes were neutral. The branch throughput oracle matched OTP and reported
`callext_bif` at 14.24x.

Residuals after this lane need a fresh profile before the next change. The
likely remaining suspects are generic dispatch in `Dispatcher<P>::run_slot`,
`tagged::view`, `store_register`, `op_gc_bif2`, residual `Term` drop/clone,
and the remaining trace/TLS gates.

Follow-up: the next lane moved the static append self-tail loop into the JIT
itself. See `docs/perf/runs/jit-static-append-callext-2026-07-07.md` and the
`dreamvm-jit-cranelift` scope doc for the current residual.

### Shrink the per-call `ReturnFrame` -- box the rare trace mark (landed)

The next dispatch lever after the C4 flip shipped default-ON, found by sizing the
hot-path types rather than guessing (`size_of` probe): `ReturnFrame` was **112
bytes**. Every non-tail `call` pushes one and the matching `return` pops it --
`fib` does this 2^N times, and it is the dominant per-call memory traffic on the
compute-bound path now that the GC spine is no longer the bottleneck.

The bloat was `return_trace: Option<ReturnTraceMark>` carried INLINE.
`ReturnTraceMark` holds two `String`s plus a `Pid` (~80 B), but it is `None` for
every untraced call -- i.e. the entire `fib`/`sieve` hot path. Boxing it to
`Option<Box<ReturnTraceMark>>` drops `ReturnFrame` from **112 -> 32 bytes** (the
common `None` frame is now `{ return_ip, return_module, caller_y_top, null-box }`),
so a non-traced recursive call pushes/pops ~3.5x less. The box allocates only on
the rare traced-call path (a `{return_trace}` / `{exception_trace}` match-spec
action was armed). This is the same trade-off `Exception` already makes for its
rare optional fields (`top_frame_args`, `captured_stack`, etc.). Behaviour is
bit-identical: the mark's fields auto-deref through the `Box` at the single
`op_return` consumption site; the two construction sites wrap in `Box::new`.

The change is confined to `dreamvm-interp` (`ReturnFrame.return_trace`,
`ReturnTraceMark`, and the trace mark constructors all live in `lib.rs`; no other
crate references the field) and is layout-robust -- it reduces data movement, not
code layout, so it does not perturb the hot loop's codegen the way the C12/C13
monolith-size effects did.

**Measured** (`cargo bench -p dreamvm --bench fib`/`--bench sieve`, flip-ON
default build, criterion `--baseline` before vs after, p < 0.05 unless noted):
`fib/n25` **-5% to -8.6%** (reproduced across runs); `sieve/n1000` **-4.5%**;
`sieve/n5000` **-3.7%**. `fib/n30` and `sieve/n100` trended positive but sat
within the noise floor of a contended machine (load ~22 during the sweep).
Full interp suite (flip-ON default AND `--no-default-features`) + bytecode-exec +
differential oracle stay green (zero behaviour change). Residual (the per-call
`Arc::clone(&self.cur_module)` for `ReturnFrame.return_module`) was the next
lever -- closed by C16 below.

### Drop the per-call `return_module` Arc clone -- lazy cross-module stamp (landed, C16)

The residual the `ReturnFrame`-box note flagged: every non-tail local `call`
pushed `return_module: Some(Arc::clone(&self.cur_module))` and the matching
`return` dropped it -- one atomic increment/decrement RMW pair per call on the
same-module recursion spine (`fib`, `sieve`, `list_walk`: one `call` per
recursion step). Under the **flip-ON default** build this measured as a real
lever (~4% of `fib28` when removed entirely; the snapshot build showed no
change, confirming the brief's "measure the build that ships" rule -- the
atomic traffic only bites under the copying collector's layout).

It cannot simply be dropped to `None` unconditionally: a cross-module *tail*
call (`call_ext_only` / tail `apply`) reassigns `cur_module` WITHOUT pushing a
frame, so the frame the call will eventually return through must carry the
module to restore (the OTP gen_server <-> gen mutual-tail-call pattern). The
fix recognises that a local `call`'s target is ALWAYS in `cur_module` (it
resolves the label against `cur_module`), so at push time the return module IS
`cur_module` -- recording `None` (intra-module) is correct UNLESS the callee
later tail-calls cross-module. That single case is repaired lazily:
`stamp_caller_return_module` stamps the pre-tail-call `cur_module` onto the top
`None` frame at each cross-module-tail-without-frame site (the two user-module
arms of `op_call_ext_only`, the tail arms of the `apply/2` and `apply/3`
intercepts, and `op_apply_last`). The stamp's one `Arc::clone` runs only on the
rare cross-module-tail path, off the hot same-module spine. The stacktrace walk
already treats a `None` frame as "inherit the module from the frame above"
(`build_stacktrace_term`), so a same-module run of `None` frames reports the
right module unchanged.

**Measured** (`cargo bench -p dreamvm-interp --features unsafe-arena --bench
dispatch`, flip-ON build, criterion before/after, p < 0.05): `fib28` **-2.4%**
(80.7 -> 75.4 ms); `list_walk:sum_built(2000)` **-17% to -22%** (387 -> 339 us,
its fold recurses one `call` per cons step so it pays the clone hardest);
`factorial(20)` neutral (tail-recursive -- `call_last` pushes no frame, so the
lever does not touch it; runs bounced within the noise floor of a contended
host). Confined to `dreamvm-interp` (no cross-crate signature change). Behaviour
validated zero-change: interp suite (default / `--features unsafe-arena` /
`--no-default-features`), the `dreamvm-sched` suite (435 tests, flip-ON,
including the cross-module + gen_server oracles), and the `dreamvm` crate suite
(282 tests, flip-ON default, including `cross_module_try_apply` and
`phase3_otp_boot`'s real OTP boot) all green.

**Tried and dropped (no-win, per the C13/eval_operand discipline):**

- **Boxing the dispatch error (`Result<DispatchStep, Box<InterpError>>`).** A
  `size_of` probe showed the then-current per-instruction
  `Result<DispatchStep, InterpError>` was 80 B, dominated by the inline
  `Exception` in `InterpError::Exception`.
  Boxing it to shrink the hot return ABI **regressed** `fib28` ~35% and
  `list_walk` ~33%: `dispatch_instr` is inlined into `run`'s ~70 KB hot loop,
  and the extra `.map_err(Box::new)` landing pad perturbed its codegen layout --
  the same irreducible layout sensitivity C12/C13 documented. The 80 B Result is
  not the bottleneck; reverted.
- **Hot dispatch-arm reordering.** The `match instr` over the `Instruction` enum
  compiles to a jump table on the discriminant (O(1), order-independent), so arm
  order is not a lever.

### Superinstruction encoding lever -- attempted, reverted (codegen-bound no-win, C17)

ADR 0018's highest-priority interpreter dispatch lever: fuse a frequent
consecutive opcode PAIR into one dispatch, paying the switch-dispatch cost once.
The pair was chosen by COUNTING, not guessing -- a throwaway thread-local
adjacent-opcode-pair profiler over the real `fib(28)` and
`list_walk:sum_built(2000)` `.beam` fixtures (driven through
`call_function_with_policy`, so the dynamic profile is execution-weighted, not
static). Findings:

- `move` is **~18.2%** of all fib dispatches; `move -> move` is **~9.1%** of
  fib's adjacent pairs -- the OTP compiler emits back-to-back arg-shuffle moves
  before every recursive `call` (fib's `move X0,Y0; move X1,X0`).
- Markers are even more frequent (`Label` ~18.2% + `Line` ~4.5% of fib
  dispatches) but are metadata no-ops whose fusion would touch reduction
  accounting (`Label`/`Line` each currently cost 1 reduction -- itself a minor
  reduction-model divergence the oracle does not check), out of scope for a
  pure-encoding lane.

The fusion was implemented as an **in-dispatch lookahead** inside `op_move` (NOT
a new IR `Instruction` variant -- that would require an out-of-scope
`dreamvm-ir` edit; the lookahead keeps the change confined to interp and adds no
hot match arm): after a `move`, peek `module.instructions.get(ip)` and, if it is
also a `move`, execute it in the same dispatch turn, charging its reduction so
`fcalls` stays bit-identical to the per-instruction path. It worked *by
construction* -- the profiler confirmed fib's total dispatches fell **11.31M ->
10.28M (~9.1%)** and every `move->move` pair collapsed -- and behaviour was
preserved everywhere: interp (300 + 2 oracle), `dreamvm-sched`, and `dreamvm`
(64, incl. the real-OTP-boot + cross-module + `compile_forms_probe` oracles) all
green under BOTH flip states (the real `.beam` C-BEAM oracles are the ADR-0008
behaviour-preservation proof).

**But it REGRESSED the headline `fib28` wall-clock under `--features
unsafe-arena`: +8% (p=0.00) reproduced as +19.5% (p=0.00) on a second run**,
while `list_walk` improved ~7% and `factorial20` was noise. An `if let`
pair-only variant (instead of the `while let` run) regressed fib *harder*. A
**9.1% dispatch-count reduction produced a wall-clock LOSS on the call-bound
path.** This is the identical irreducible inlined-hot-loop codegen sensitivity
documented for C12/C13 and the boxed-`Result` attempt above: `op_move` is
inlined into `run`'s ~70 KB hot loop, and the added lookahead branch perturbs
LLVM's layout of the call-bound path by more than the saved dispatches buy back.

Per the lane's measure-driven discipline (no-win => revert), the working tree
was restored byte-identical to baseline. **Lesson: dispatch-count is not a proxy
for wall-clock in this codegen-fragile loop.** The encoding axis (any fusion
that adds to the inlined match/arm bodies) is closed for the interpreter. The
only remaining live ADR-0018 dispatch lever is switch->threaded dispatch
(`become`/`musttail`, nightly-gated), which restructures the loop itself rather
than adding to the inlined match -- the one path that can escape this layout
ceiling.

### Precise GC rootset from the resume op -- `resume_live_x_extent` (landed, C12)

The copying-collector flip (`unsafe-arena`) needs the slot-boundary GC to root
only the X registers that are LIVE at the collection point -- OTP's
`setup_rootset` over `objv[0..p->arity)` -- not the conservative full 1024-slot
file (which the C6/C9 correctness arc rooted to avoid a UAF). The recorded
`gc_live_hint` cannot supply that bound: it is from a PAST gc_bif/allocate op, so
under the trace it is stale (the process may have written live values into higher
registers since), which is exactly the use-after-free 9.10.1 hit.

The fix is a free function **`resume_live_x_extent(op: &Instruction) ->
Option<usize>`**. The scheduler calls it at a reduction-exhaustion yield with the
RESUME op (the op at `process.ip` that has not yet run). That op is never stale,
and the BEAM calling convention guarantees the registers it does not name are
dead, so its live-X bound is sound: `call`-family -> `arity` (OTP's
`p->arity`-at-context-switch); `call_fun` -> `arity+1`; `apply` -> `arity+2`;
`allocate`/`test_heap`/`gc_bif{1,2,3}` -> their `live` operand; every other op ->
`None` (the scheduler falls back to the conservative full scan). Verified against
`erts/emulator/beam/jit/x86/process_main.cpp` (`context_switch: c_p->arity =
mfa->arity`) and `erl_gc.c:setup_rootset`. Sound under the flip (54/54 +
poison-clean); ~19% off sieve N=5000 on the GC-heavy scheduler path. Pinned by
`resume_live_x_extent_*` unit tests. See c4-copying-collector.md 9.11.15 -- which
also records that this does NOT close the fib regression (fib never GCs; the fib
cost is a flip-wide dispatch codegen effect, a separate blocker).

## Test strategy

- **Real fixtures:** the bytecode-execution tests run committed `.beam`
  fixtures from `dreamvm-test-fixtures` (`factorial`, `arith`, `compare`,
  `guards`, `exceptions`, plus the v0.3-v0.6 families: `try_catch_test`,
  `fun_call_test`, `recv_marker_test`, `function_clause_test`, the bignum /
  float / binary-match / binary-construct fixtures, etc.).
- **Differential oracle:** `crates/dreamvm-interp/tests/oracles/interp_oracle.toml`
  asserts return value, exception class, and exception reason against the
  committed C BEAM oracle (~160 entries across ~19 fixtures, grouped and run by
  `tests/oracle.rs`). The schema also carries `scheduled` and `known_divergence`
  fields; it does NOT carry a reduction field (see the reduction-assertions note
  under Deferred).
- **Constructed-input unit tests:** opcode arms, `InterpError` variants, and
  DREAM-internal invariants (reduction charging, y-stack watermark, dispatch
  module routing) that the real fixtures do not isolate.
- **Unit tests for opcode arms:** each dispatcher arm covered by at least one
  happy-path and one error-path test.
- **InterpError variant coverage:** each variant driven by at least one test.
- **SchedulingPolicy substrate tests:** `LatencyPolicy::SLOT_BUDGET` pinned to
  4000; `ProcessImpl::new` initialises `fcalls` to `SLOT_BUDGET`;
  `call_function_with_policy::<LatencyPolicy>` runs `fact(20)` correctly.
- **Property tests:** deferred to v0.2 (no `proptest` dependency wired).

## Runtime stance

The dispatch loop itself is synchronous: it has no `async fn` and never awaits.
The crate does depend on `tokio` directly, but only for the port-BIF intercept
(`try_intercept_port`, plus `try_intercept_send` for `erlang:send/2,3` to a
port), which calls `tokio::runtime::Handle::current()` to spawn executable port
opens and reap port closes -- the interpreter always runs on a scheduler thread
that is a tokio worker, so the handle is valid there. The `!` opcode (`op_send`)
and the `erlang:send/2,3` BIF (`try_intercept_send`) share one port-bang helper,
`dispatch_port_bang_op`, so a port target behaves identically through either
surface (both back onto OTP's `do_send`); a malformed bang-op surfaces a
`badsig` exit to the port owner via `ProcessTable::deliver_port_badsig`.
`try_intercept_send` returns `None` for every non-port target so pid / ref /
registered-name / `{Name, Node}` sends fall through to the generic
`erlang:send` BIF unchanged.
Genuinely async BIFs (blocking I/O, `pg` queries) do not block the dispatch
loop: they return `BifReturn::Trap(future)` and the scheduler drives the future
off the dispatch thread, resuming the parked process via `InterpError::Trapped`
when it resolves. `Handle::block_on` inside a BIF body is the anti-pattern this
trap-resume substrate exists to avoid (see `resilience.md`).

### ProcessBifCtx (B3c addition; grew across E2-v0.6)

`pub struct ProcessBifCtx<'a>` -- the scheduler-owned context threaded into
process-aware BIF dispatch. Grew well past its original six fields as the
ETS / port / code-server / higher-order-BIF surfaces landed. Current fields:
- `table: &'a mut ProcessTable` -- the process table.
- `process_bif_table: &'a ProcessBifTable` -- the process BIF dispatch table.
- `atom_table: &'a AtomTable` -- for EXIT/DOWN message construction in the
  signal drain.
- `wakeups: Vec<Pid>` -- PIDs woken by message arrival.
- `signal_wakeups: Vec<Pid>` -- PIDs woken by signal arrival.
- `lists_ho_bif_table` / `maps_ho_bif_table` / `ets_ho_bif_table:
  Option<&'a ...>` -- higher-order BIF tables (`lists:foreach/2`,
  `maps:fold/3`, `ets:foldl/3`, ...) whose funs the interpreter invokes.
- `ets_bif_table: Option<&'a EtsBifTable>` + `ets_registry:
  Option<&'a mut EtsRegistry>` -- the `ets:*` BIF surface and live table store.
- `port_table: Option<&'a mut dreamvm_port::PortTable>` -- the live port table
  for the `open_port/2`, `port_command/2`, `port_close/1`, `port_connect/2`,
  `port_info/{1,2}` intercepts (and `system_info(port_count)`).
- `module_table: Option<Arc<HashMap<AtomIndex, Arc<DreamModule>>>>` -- the
  loaded-module map for cross-module dispatch (G1b).
- `code_server: Option<&'a mut CodeServer>` + `code_path:
  Option<&'a mut CodePath>` -- the `code:*` intercept + auto-load surface.
- `init_args: Option<&'a InitArgs>`: boot `init:get_argument/1` and
  `init:get_arguments/0` arguments. Direct lookups use a per-flag map;
  full-list walkers use ordered flag occurrences so OTP code such as
  `user_sup:check_flags/3` sees `-noshell` / `-user` in source order.
- `loaded_modules: Vec<Arc<DreamModule>>` -- modules auto-loaded this slot,
  drained back to the scheduler.
- `halt_request: Option<&'a mut Option<i32>>` -- `erlang:halt/{0,1}` exit code.
- `halt_caller: bool` -- GAP-12 per-caller fate flag. `maybe_arm_halt_drain`
  sets it on the `erlang:halt/{0,1,2}` flush=true integer-status path so the
  runtime-BIF intercept terminates the *calling* process AT the halt site
  (`DispatchStep::Halt`), matching OTP's `halt_2` -> `erts_halt` which never
  returns to its caller. Orthogonal to `halt_request`: that arms the VM-wide
  drain so *other* processes' pending io flushes before the OS exit; this flag
  is the caller's fate. Distinct because `init:stop/{0,1}` / `init:reboot/0`
  also arm `halt_request` but ARE async (their caller returns `ok` and runs on,
  per OTP `init.erl`) -- only `erlang:halt` stops the caller. Reset per slot;
  the four intercept sites (the two `finish_intercept_value_or_halt` calls plus
  the two apply-path inline checks) consume it within the slot. Without it, the
  `ok` placeholder fell through and bytecode after `halt` ran -- the dialyzer
  `{badmatch, ok}` (`dialyzer --version`/`--help` do
  `io:format(...), erlang:halt(0)`).
- `persistent_term_table: Option<Arc<PersistentTermTable>>` -- the
  `persistent_term:*` store.
- `scheduler_info: Option<SchedulerInfo>` -- scheduler count / id / SMP flag
  for `system_info` and `statistics`.

Passed as `Option<&mut ProcessBifCtx<'_>>` into `Dispatcher::run`,
`run`, and `dispatch_loop`. The `CallExt` and `CallExtOnly` opcode arms
check the `ProcessBifTable` (and the ETS / port / HO / code intercepts) as
fallbacks when the main `BifTable` has no match for an MFA. Callers that do not
need process BIFs (unit tests, single-process paths) pass `None`.

**`maps:iterator/2` dual-table exception.** `maps:iterator/2` is registered in
both the main `BifTable` (atom-Order forms) and the maps HO table
(fun-comparator Order). The main `BifTable` wins by position, so the
`Some(bif_ref)` arm at each `CallExt`/`CallExtOnly` site carries a guard --
`is_maps_iterator_fun_order(module, func, arity)` -- that yields to the
fallback chain (reaching the maps HO table, Fallback 2b) when the second
argument is a `Repr::Fun`. Without it, a `maps:iterator(Map, Fun)` call would
hit the non-HO BIF, which has no process context to evaluate the comparator and
wrongly raises `badarg`. The atom-Order and non-fun-non-atom (badarg) cases stay
on the regular BIF fast path. This is the only such dual-table BIF; mirror the
guard if another fun-vs-atom-overloaded BIF is added. The fun-Order routing is
covered end-to-end by the `maps_iterator_fun` oracle fixture (descending /
ascending walk + badarg), which runs `scheduled = true` because the maps HO
table is only wired on the scheduler path.

The `Scheduler` in `dreamvm-sched` wires the ctx on each slot using its
`self.table` (mutable borrow, scoped to the dispatcher call),
`self.process_bif_table` (immutable borrow), and `self.atom_table`
(shared Arc, accessed via deref).

### Signal drain at LoopRec (E2)

At each `LoopRec` dispatch boundary, before scanning the inner message
queue, `dispatch_loop` drains the current process's `signal_queue` via
`process.next_signal()`. Each signal is type-dispatched:

- `Exit`: calls `SignalDispatch::deliver_exit_signal` (handles trap_exit
  gate, EXIT message construction, kill-bypass). If the process dies,
  returns `InterpError::Exception` so the scheduler handles cleanup.
- `Down`: calls `signal_queue::down_message` to build `{'DOWN', ...}`
  and pushes into the process's mailbox.
- `Monitor`: inserts into `monitors_in`.
- `Link`/`Unlink`: inserts/removes from `links`.

OTP: matches the drain driven by `erts_proc_sig_receive_helper` in
`erl_proc_sig_queue.c:7716` (called at `msg_instrs.tab:88` when the inner
message queue is empty at the `loop_rec__` label). Non-message signals are
processed before the `loop_rec` message scan resumes in the C BEAM.

The `Exit` arm composes four independently-specified concerns -- `link_exit`
(direct `exit/2` vs link/DOP_EXIT propagation), `normal_kills` (the
`exit(self(), normal)` self-quirk), the `kill`->`killed` rewrite (gated on
`op == EXIT`), and `trap_exit` -- so the full cross product is locked by the
`exit_signal_composition_matrix` test against OTP `handle_exit_signal`
(`erl_proc_sig_queue.c:4738-4769`). The reason term observers see is captured
before delivery: a link-propagated `kill` stays `kill`, while a direct
`exit/2 kill` becomes `killed`.

### Selective receive: message + seq_trace token consumed in lockstep

`op_remove_message` removes the matched message at the mailbox **save pointer**
(index K after a selective receive skipped K non-matching messages), and must
install that message's seq_trace token. The token lives in the parallel
`Process::mailbox_tokens` queue (positionally aligned with the mailbox), so the
matched message's token is at the **same index K**. The single call
`Process::consume_current_message_token()` removes both at the save-pointer
index and returns the token, keeping the two queues from desyncing.

OTP reads the token from the message at the save pointer, never the queue head:
`remove_message` does `msgp = erts_msgq_peek_msg(c_p)` which returns
`*c_p->sig_qs.save` (`erl_proc_sig_queue.h:2302-2306`), then
`SEQ_TRACE_TOKEN(c_p) = ERL_MESSAGE_TOKEN(msgp)` (`emu/msg_instrs.tab:179`).
The earlier DREAM code consumed the message at the save pointer but popped the
token from the FRONT (`pop_mailbox_token` == `pop_front`), which installed
message 0's token for any K >= 1 -- a Gate-1 seq_trace desync, now closed and
locked by `selective_receive_installs_matched_message_seq_trace_token`
(the failing-first test: front-pop installs label 10, the matched-message token
is label 999).

`op_loop_rec` does a single mailbox lookup per iteration: it peeks the
save-pointer message once (`get_mut(pid).and_then(peek_current().cloned())`)
and branches on the `Option`, rather than the prior `is_some()`-then-`cloned()`
double `get_mut(pid)` HashMap lookup on the receive hot path. Semantics are
identical (peek-or-jump-to-`fail`); see the C12-C16 dispatch-codegen notes
below before perturbing this loop further.

## Dependencies

Foundation / IR:
- `dreamvm-atom-table`. Atom identity resolution.
- `dreamvm-error`. `Exception` type and atom interner trait.
- `dreamvm-ir`. `DreamModule`, `Instruction`, `Register`, `Label`.
- `dreamvm-term`. `Term`, `Repr`, `Pid`.
- `erly-symbols`. `Pid`, `Atom` identity types.
- `erly-erl-term`. `file:consult/1` term parsing (paired with `dreamvm-etf`).

BIF surface:
- `dreamvm-bif-erlang`. Static BIF registry + `ProcessBifTable`.
- `dreamvm-bif-lists` / `dreamvm-bif-maps` / `dreamvm-bif-traits`. Higher-order
  BIF tables (`lists:*`, `maps:*`) and the native-record trait surface.

Runtime / process:
- `dreamvm-process`. `ProcessTable` for `ProcessBifCtx`.
- `dreamvm-ets`. ETS BIF dispatch + registry.
- `dreamvm-port`. Port BIF dispatch (`open_port/2`, port count).
- `dreamvm-code-server`. `code:*` intercept + auto-load.
- `dreamvm-persistent-term`. `persistent_term:*` store.
- `dreamvm-config`. `.app` resolution for the `application_controller` intercept.
- `dreamvm-loader`. `.beam` parsing for inline auto-load.
- `dreamvm-etf`. `erly_etf::Term` -> `dreamvm_term::Term` for `file:consult/1`.
- `dreamvm-resources` (layer 5). K1 async-BIF trap-intent registry.
- `tokio` (workspace dep). `Handle::current()` for port-BIF spawn/reap only.

Support:
- `thiserror`. `InterpError` derive.
- `tracing`. Dispatch trace events.
- `imbl`. Persistent map/vector backing.

## v0.4 opcode coverage (gen_server / supervisor blocker set)

The following opcodes appear in `gen_server.beam`, `supervisor.beam`,
`proc_lib.beam`, and `gen.beam` (OTP 28.3, stdlib-7.2) but are not yet
handled by `dreamvm-interp` or `dreamvm-ir`.  They are the concrete
reason C1 (gen_server start/call/terminate), C2 (supervisor restart), and
C6 (application boot) are deferred to v0.4.

Each opcode needs: an `Instruction` variant in `dreamvm-ir`, a lowering arm
in `dreamvm-ir::lower`, and a dispatch arm in the `dispatch_loop`.

**Landed status (v0.4 sub-chunks):**
- **A1a** (12 opcodes): `jump`, `case_end`, `get_hd`,
  `get_tl`, `get_list`, `get_map_elements`, `put_map_assoc`, `put_map_exact`,
  `is_map`, `is_tuple`, `select_tuple_arity`, `trim`, `update_record`,
  `wait_timeout`.
- **A1b** (7 + bonus): `catch`, `catch_end`, `try`,
  `try_case`, `try_end`, `is_nonempty_list`, `is_tagged_tuple` (via the
  `badrecord` opcode + tuple guards); bonus `raise/2` and corrected
  `func_info` raising `function_clause` on fall-through.
- **A1c** (5 opcodes): `apply`, `apply_last`, `call_fun`,
  `call_fun2`, `make_fun3` + real `apply_fun` impl replacing P3's stub.
- **A1d** (pending commit, 8 opcodes): `recv_marker_bind`,
  `recv_marker_clear`, `recv_marker_reserve`, `recv_marker_use` (all
  no-ops; selective-receive marker optimisation deferred), `test_arity`
  (tuple arity guard), `bs_get_tail`, `bs_match`, `bs_start_match4`
  (binary match stubs at v0.4; **real implementation landed at v0.5 A1**
  -- see below).

### v0.5 A1: real binary pattern matching (consume/match side)

Binary pattern matching is implemented in `dispatch::binary`. The match
context is `dreamvm_term::BinaryMatchContext` (`Repr::MatchContext`):
shared base bytes (`Arc<[u8]>`) + current bit offset + total bit length.
Construction (`bs_create_bin`) lands alongside it in the same module as
chunk A2 (see below).

Opcodes implemented:
- `bs_start_match3` / `bs_start_match4` -- build a match context from a
  binary (or reuse an existing one for the `resume` case); branch to `fail`
  on a non-bitstring. OTP `erts_bs_start_match_3` (`erl_bits.c:81`). OTP 28
  `.beam` files emit `bs_start_match3` directly (the loader lowers
  `bs_start_match4` to it); both forms are handled.
- `bs_match` -- the OTP 25+ combined opcode. Its third operand is a command
  list, decoded in `dreamvm-ir` into typed `BsMatchCommand`s and executed
  left-to-right against a clone of the context, committing the advanced
  context and extracted register writes only on full success (so a failed
  match branches to `fail` with nothing committed -- BEAM-faithful because
  the leading `ensure_*` command checks length before any advance).
  Commands landed: `ensure_at_least`, `ensure_exactly`, `integer`
  (signed/unsigned, big/little/native endian, size, unit -> i64/BigInt per
  OTP `erts_bs_get_integer_2`, `erl_bits.c:170`), `binary` (fixed size +
  `all`), `=:=` (literal big-endian compare), `skip`, `get_tail`.
- `bs_get_tail` -- standalone tail extraction (proc_lib emits this lone).
- `bs_get_position` / `bs_set_position` -- save/restore the bit offset as a
  small integer (backtracking / cross-function resume).

**Landed -- bit-binary chunk 2 (match side):**
- **Non-byte-aligned binary/tail results.** A `binary`/`get_tail` command (and
  the standalone `bs_get_binary2` / `bs_get_tail`) that produces a sub-byte
  result now returns a `Repr::BitBinary` view over the shared base via
  `Term::bitstring/3`, not `UnsupportedInstruction`. A byte-aligned result is
  demoted back to `Repr::Binary` by the constructor, so the byte-aligned
  HTTP/header/proc_lib/logger shape (`<<Len:16, Type:8, Rest/binary>>`) is
  byte-for-byte unchanged. `start_match` also seeds a context *from* a
  `BitBinary` (re-matching a bitstring tail). The transitively-unblocked
  codepoint/int/float reads in a clause that also binds a sub-byte tail
  (`bs_get_integer2` unaligned, `bs_get_utf8`/`utf16`, `bs_get_float2`) now
  succeed because the clause as a whole is representable. Fixture:
  `bin_match_bits.beam`. The construct side (`bs_create_bin` sub-byte result)
  landed in chunk 3 (see the construct section below); the
  `is_binary`/`is_bitstring`/`bit_size`/`byte_size` BIFs over a `BitBinary`
  remain chunk 4 (see `docs/design/bit-level-binary-representation.md`).
- **`utf8`/`utf16`/`utf32` match segments.** These do *not* appear in the
  OTP 28 `bs_match` command set -- the compiler emits separate
  `bs_get_utf8`/`bs_get_utf16`/`bs_get_utf32` opcodes for them. Those
  opcodes are not yet lowered or dispatched. v0.6-IN. *Engineering reason:*
  they are distinct opcodes with their own decode/dispatch; they land when a
  fixture forces them (no proc_lib/logger/HTTP-header path observed needs
  UTF extraction in a match).
- **Float-in-match (`bs_get_float2`).** Separate opcode, not a `bs_match`
  command; deferred with the UTF segments. v0.6-IN. *Engineering reason:*
  no current blocker path extracts a float from a binary match.

### v0.5 A2: real binary construction (construct/produce side)

Binary construction is implemented in `dispatch::binary` (`create_bin`),
backed by `dreamvm_term::BinaryBuilder`. The single opcode is
`bs_create_bin`, the OTP 25+ combined construction instruction; its
segment list is decoded in `dreamvm-ir` into typed `BsConstructSegment`s
and appended left-to-right into a `BinaryBuilder`, which is `finish`ed into
the canonical bitstring term written to the destination register -- a
`Repr::Binary` for a byte-aligned result, a `Repr::BitBinary` for a genuine
sub-byte result (bit-binary chunk 3).

**Verified against OTP 29.0.1:** binary construction emits *only*
`bs_create_bin`. The legacy `bs_init*` / `bs_put_integer` / `bs_put_binary`
/ `bs_put_utf*` / `bs_put_float` / `bs_append` family does **not** appear in
OTP 28/29 `.beam` output (checked via `erlc -S` across integer/binary/utf/
float/string/append/sub-byte shapes), so those opcodes are intentionally
not implemented -- implementing dead opcodes would be speculative.

Segment types landed: `integer` (big/little/native, size, unit;
two's-complement truncation per `erts_bs_put_integer`, `erl_bits.c:1019`),
`binary`/`bytes` (`all` + fixed prefix), `utf8`/`utf16`/`utf32`, `float`
(16/32/64-bit, big/little), `string` (literal bytes), and
`append`/`private_append` (`<<Acc/binary, ...>>` and
`<<Acc/bitstring, ...>>` -- seeds the builder from the source's bits, via
`from_vec`/`from_prefix` for a byte-aligned accumulator and `from_bitstring`
for a sub-byte one). A bad segment value raises `badarg` -- including a
sub-byte source in a `/binary` (unit 8) segment, per
`erts_bs_put_binary_all` (`erl_bits.c:1297`); an over-large size raises
`system_limit`; both branch to the opcode's `fail` label or raise directly
when `fail == NO_FAIL`.

The builder accumulates **bit-granularly**. `BinaryBuilder::finish` returns
`Term::bitstring`, which demotes a byte-aligned result (a sub-byte WebSocket
frame header `<<Fin:1, 0:3, Op:4, 0:1, Len:7>>` = 16 bits) to `Repr::Binary`
and keeps a genuine sub-byte result (`<<1:1>>`, `<<A/bitstring, B/bitstring>>`
summing to a non-byte total) as a `Repr::BitBinary` (bit-binary chunk 3).
There is no longer an unaligned error path -- a sub-byte construction result
is representable, no longer `UnsupportedInstruction`. Fixture:
`bin_construct_bits.beam`.

### v0.5 A3: float-arithmetic opcode family

BEAM evaluates float expressions in a dedicated float-register bank
(`process.fr_regs`), separate from the X/Y register files. DREAM implements
the full OTP-28 float-opcode family in the main dispatch loop:

- **`fconv {src, dst}`** -- coerce a term into float register `dst`. Small
  integer -> `(double)`, bignum -> nearest double (via decimal-string parse,
  OTP's `big_to_double`), float -> identity, any other term -> `error:badarith`.
- **`fmove`** -- DREAM splits OTP's single `fmove` opcode by direction at
  lowering time (the OTP `ops.tab:1337-1338` `fload`/`fstore` split):
  - `FmoveToFReg` (`fload`): float literal / float-holding register -> FR.
  - `FmoveFromFReg` (`fstore`): FR -> X/Y register, boxing a `Repr::Float`.
- **`fadd`/`fsub`/`fmul`/`fdiv`** -- FR op FR -> FR.
- **`fnegate`** -- FR -> FR (no finite check; negating a finite float is
  always finite, matching OTP).

**FP-exception model (the load-bearing detail).** OTP 24+ does NOT use the
old `fclearerror`/`fcheckerror` bracket (genop 94/95 are deprecated and never
emitted -- `lib/compiler/src/genop.tab:405`). Instead the finite-check is
**inline per arithmetic op**: `FLOAT_OP` in
`erts/emulator/beam/emu/float_instrs.tab` computes the result and immediately
checks `erts_isfinite`, raising `BADARITH0()` on a non-finite result. DREAM
mirrors this exactly: the `float_op_result!` macro checks `f64::is_finite()`
after each `fadd`/`fsub`/`fmul`/`fdiv` and raises `error:badarith` (through the
catch/try stack) on overflow or division-by-zero. **DREAM never stores an IEEE
infinity or NaN as a float result** -- `1.0 / 0.0` is `error:badarith`, not
`+inf`, matching C BEAM. This is why the arith ops and the finite-check are a
single coherent unit: shipping the arithmetic without the check would produce
`inf`/`nan` where OTP produces `badarith`.

The IR carries float registers as a dedicated `dreamvm_ir::FReg(u32)` operand
kind (distinct from the X/Y `Register` enum, since FRs hold raw doubles, not
`Term`s). The `erly-beam-disasm` decoder already surfaces `Operand::FloatReg`
and `Operand::Float`; lowering maps them into the float-op variants.

OTP source: `erts/emulator/beam/emu/float_instrs.tab` (`fconv` / `FLOAT_OP` /
`i_fadd`..`i_fdiv` / `i_fnegate` / `fload` / `fstore`);
`erts/emulator/beam/emu/ops.tab:1329-1338` (genop -> internal-op mapping).
Differential coverage: the `float_arith` fixture's argument-taking functions
(`fadd_args`..`foverflow`) in `interp_oracle.toml`.

| Opcode                | What it does                                                   | OTP module that needs it           |
| --------------------- | -------------------------------------------------------------- | ---------------------------------- |
| `apply`               | Dynamic apply: call `X[0]:X[1]/arity` with args on stack       | gen, proc_lib, gen_server          |
| `apply_last`          | Tail-call variant of `apply`; deallocates before dispatch      | gen, proc_lib                      |
| `call_fun`            | Call a fun value (closure) with arity args from registers      | gen_server, proc_lib               |
| `call_fun2`           | Extended call_fun with type tag (OTP 25+)                      | gen_server (OTP 28)                |
| `case_end`            | Raise `{case_clause, V}` when no case arm matches             | gen_server, supervisor             |
| `catch`               | Push catch frame; on exception, resume at catch label          | gen_server, proc_lib               |
| `catch_end`           | Pop catch frame; if exception, re-raise or continue            | gen_server, proc_lib               |
| `get_hd`              | Destructure cons: extract head into dst                        | gen_server, supervisor             |
| `get_list`            | Destructure cons: extract head and tail into two dsts          | gen_server, proc_lib, supervisor   |
| `get_map_elements`    | Destructure a map: extract named keys into registers           | gen_server (map-based state)       |
| `get_tl`              | Destructure cons: extract tail into dst                        | gen_server, supervisor             |
| `jump`                | Unconditional branch to label                                  | gen_server, supervisor, gen_statem |
| `make_fun3`           | Construct a closure (fun term) from a function + environment   | gen_server, proc_lib, supervisor   |
| `put_map_assoc`       | Build new map by associating keys into an existing map         | gen_server (state update)          |
| `put_map_exact`       | Like put_map_assoc but fails if key is absent                  | gen_server                         |
| `recv_marker_bind`    | Bind the receive marker to a reference (selective receive opt) | gen_server                         |
| `recv_marker_clear`   | Clear the receive marker                                       | gen_server                         |
| `recv_marker_reserve` | Reserve a receive marker slot                                  | gen_server                         |
| `recv_marker_use`     | Activate the reserved marker                                   | gen_server                         |
| `select_tuple_arity`  | Branch on tuple arity; used for multi-clause pattern dispatch  | gen_server, supervisor             |
| `trim`                | Shrink the Y-register frame by N slots                         | gen_server, proc_lib               |
| `try`                 | Push try frame; on exception, resume at handler label          | gen_server, supervisor             |
| `try_case`            | Enter the try exception handler; places class/reason in regs   | gen_server, supervisor             |
| `try_end`             | Pop try frame when no exception was raised                     | gen_server, supervisor             |
| `update_record`       | Construct a new tuple with selected fields updated (OTP 26+)   | gen_server (OTP 28)                |
| `wait_timeout`        | Block until message or timeout; branches on timeout            | gen_server (receive with timeout)  |
| `bs_get_tail`         | Binary-syntax: get remaining tail of a binary match context    | proc_lib                           |
| `bs_match`            | Binary pattern match (OTP 25+ combined opcode)                 | proc_lib, logger                   |
| `bs_start_match4`     | Start a binary pattern match context                           | proc_lib                           |
| `is_map`              | Type test: fail if src is not a map                            | gen_server (map guard)             |
| `is_tuple`            | Type test: fail if src is not a tuple                          | gen_server, supervisor             |

Total: 31 opcodes.  Landing all 31 unblocks C1, C2, and C6 end-to-end.
Each opcode should arrive with a real `.beam` fixture entry and a
differential oracle entry.

**Note (v0.4 P3):** when A1 lands `make_fun3`, `call_fun`, and `call_fun2`,
it must also replace the stub body of
`BifProcess::apply_fun` on `ProcessImpl<P>` with a real dispatcher call.
The P3 stub raises `apply_fun_not_yet_implemented` until then; the A1 commit
owns the replacement in a single focused change.

## v0.5 D1b -- cross-module dispatch: auto-load on miss (landed) + BIF precedence (Phase 0, landed)

**On-demand auto-load (landed, task #67/D1b).** On a cross-module
call/apply where the target module is not in the `module_table`, the
interpreter no longer raises a bare `undef`. It signals
`InterpError::ModuleNotLoaded { module, resume_ip }`; the scheduler's
`ensure_module_loaded` resolves the `.beam` on the `CodePath`, loads +
registers it (in both the `CodeServer` and the interp `module_table`),
and re-runs the slot at `resume_ip` -- mirroring OTP
`error_handler:undefined_function/3`. The `apply_fun` closure-body path
cannot do a scheduler round-trip (it runs in a non-preemptible nested
loop), so it loads the missing module **inline** (`inline_load_module`)
and re-enters. A failed load arms a per-process `failed_autoload` hint so
the re-dispatch raises a catchable `undef` rather than looping. A
present-module/missing-export also raises a catchable `undef` (never a
panic). `cur_module` is persisted into `dispatch_module` on a miss so an
`a->b->c` chain resumes in the correct module. The `code:*` BIFs
(`ensure_loaded`/`load_file`/`which`/`where_is_file`/`get_path`/
`add_path*`/`lib_dir`/`is_loaded`) are intercepted in the dispatch loop
ahead of the auto-load fallback so a `code:*` call does not try to
auto-load `code.beam`.

**`standard_error:start_link/0` intercept (landed).** On kernel boot under
`-nouser` mode OTP's `standard_error_sup` always starts a server that calls
`prim_tty:load/0` -> `erlang:load_nif/2`. DREAM has no NIF runtime, so the
cascade raised `error:undefined` and flooded logs with 6+ supervisor crash
lines per boot. The fix: `try_intercept_standard_error` fires before the
autoload path for calls to `standard_error:start_link/0` and returns a
synthetic `{ok, Pid}` immediately (a spawned do-nothing process), so
`standard_error_sup` reports a normal start and the `prim_tty` NIF path
never runs. `standard_error.beam` is intentionally NOT autoloaded by this
path. Regression test: `standard_error_sup_absent_under_nouser` (boots kernel
and asserts `standard_error.beam` is absent from the code server).

**BIF precedence over auto-loaded stubs (landed, Phase 0, task #71).**
The auto-load path exposed a dispatch-precedence asymmetry: `CallExt` /
`CallExtOnly` checked the BIF registry before the `module_table`, but
`apply` / `apply_last` / `apply_fun` external / the `erlang:apply/3`
intercepts / `CallFun` / `CallFun2` external-fun arms checked the
`module_table` first. Once the auto-loader pulled the *real* OTP `.beam`
into the table, a function whose body is `erlang:nif_error(undef)` (the
C-BIF stub shape) would execute through those paths instead of the
registered native BIF (verified: `lists:member/2` -> `undef` via the
apply path).

Phase 0 unified the precedence on every site (`CallExt`,
`CallExtOnly`, `Apply`, `ApplyLast`, `CallFun`, `CallFun2`,
`apply_fun` external fun, the `erlang:apply/3` intercepts in both
`CallExt` and `CallExtOnly`) on the BEAM-faithful invariant: **a
`bif.tab` function's `.beam` stub body is never executed -- the
registered native BIF wins even after the module is auto-loaded.**

Companion landings:

- `dreamvm::build_bif_table` is the canonical builder, exposed
  publicly. The daemon (`dreamvm-cli daemon`) and the `inspect ir`
  subcommand now construct schedulers through it. Bare
  `BifTable::new()` survives for unit-tests that exercise only the
  built-in `erlang:*` set. `dreamvm-bif-jiffy` joins the merged table.
  `dreamvm-bif-pg`'s trait-based dispatch (`PgBifDispatch` /
  `PgHostBifDispatch`) is intentionally NOT in `build_bif_table` -- it
  needs a runtime `PgHostHandle` that does not exist until the daemon
  attaches the supervised host; wiring it requires its own scheduler
  context slot (parallel to `ProcessBifCtx`), tracked as a follow-up.
- `dispatch_trace.rs` adds a structured trace surface: every BIF /
  process-BIF / user-module / autoload / undef decision emits a
  `tracing::trace!` event at target `dreamvm_interp::dispatch` with
  site + `M:F/A`. Enable with `DREAM_LOG=dreamvm_interp::dispatch=trace`.
  Zero-cost when the filter is off (tracing callsite interest check;
  the CURRENT_PID thread-local is read only after the gate passes).
  Migrated from the old `DREAMVM_TRACE_DISPATCH=1` env-gated eprintln!
  approach (#73 chunk 1). This is the Phase 3-5 empirical-boot-loop
  instrument. The 2026-06-12 blind-spot closure made the coverage
  real: `op_call_ext`/`op_call_ext_only` (the hot sites) and `Bif0`
  now emit `process_bif` outcomes, `CallFun2` traces (the historical
  `trace: bool` silence was deleted), and message sends have their
  own separately-gated target `dreamvm_interp::send` (from-pid,
  to-summary, cheap payload tag -- never full-term formatting).
  Residual gaps are in `backlog.md` ("Dispatch-trace residuals").
- Regression matrix: `crates/dreamvm-sched/tests/
  bif_precedence_over_stub.rs` registers a synthetic `d1c_stub:stub_fn/1`
  native BIF, places a real `.beam` whose body is
  `erlang:nif_error(undef)` on the code path, and exercises every site
  (CallExt, CallExtOnly, Apply, ApplyLast, apply_fun external,
  erlang:apply/3 call + tail). Each must return `native_wins`, never
  `undef`.

## Open questions

- **Call stack representation.** RESOLVED. The shape settled: `call_stack:
  Vec<ReturnFrame>` where `ReturnFrame` carries `{ return_ip, return_module,
  caller_y_top }` for cross-module return + Y-frame restore; Y-registers live in
  a separate `y_stack` with a `y_top` watermark; catch/try frames live in the
  paired `catch_stack` / `module_catch_stack`. The collector walks these as the
  root set.
- **`FuncInfo` stack frame population.** SETTLED as a no-op. `func_info` does
  not populate a per-instruction stack frame; on fall-through it raises
  `function_clause` (the BEAM-observable behaviour). Stack traces are
  materialised from the live call stack at raise time
  (`build_stacktrace_term`). UPDATE: location slots are no longer `[]` -- each
  frame now carries `{file, File}, {line, Line}` resolved from the module's
  `Line` chunk via `DreamModule::line_map` (see "v0.6 stacktrace fidelity"
  above). The `[]` (or `[{ip, N}]`) slot remains only for modules compiled
  without a `Line` chunk.
- **`ProcessBifCtx` / `#[bif(wants_process = true)]` macro extension** --
  RESOLVED. `wants_process = true` shipped at v0.3 B3c / E2. Process BIFs
  are dispatched via `ProcessBifTable` alongside the main `BifTable`; the
  dispatch loop checks both registries at `CallExt`/`CallExtOnly` sites.
- **`GcStrategy` trait methods.** Currently a marker-only trait; the hook
  methods (allocation trigger, minor/major collection entry points, root-walk
  callback) need to be settled with `dreamvm-gc` before v0.2 A6. The
  `GcStrategy` associated type on `SchedulingPolicy` is already in place.
- **`ThroughputPolicy` consumer.** The generic substrate is ready. The concrete
  `ThroughputPolicy` impl should land only when `dreamvm-sched`'s `Pool<P>` has
  a real workload to validate it (currently projected for v0.2 B2, but the plan
  notes "don't pre-build pools without a forcing consumer"). Confirm the
  `ThroughputPolicy` landing point before B2 begins.
- **Trait location: `SchedulingPolicy` family currently in `dreamvm-interp`.**
  Revisit at B2 to decide if the trait family should move to a new
  `dreamvm-policy` crate to avoid `dreamvm-sched` and `dreamvm-process`
  reaching into `dreamvm-interp` for trait references. Tracked by the
  forcing-function discipline: the right time to extract is when the
  second consumer exists.

### Post-mortem follow-ups (v0.6 pickup)

Items deferred from v0.3-v0.5 that need v0.6 attention.

- **`ProcessImpl<P>` generic leakage in tests** (post-mortem G). The
  public alias `Process = ProcessImpl<LatencyPolicy>` works today
  because only LatencyPolicy exists. Many test sites + some BIF
  call sites write `ProcessImpl<LatencyPolicy>` explicitly.
  ThroughputPolicy landing -> wide update unless cleaned up. Cheap
  find/replace. v0.6 cleanup.
- **`InterpError::UnsupportedInstruction(String)` carries Debug-
  formatted opcode name** (post-mortem V). Debug format may change
  between Rust versions; downstream tools can't programmatically inspect
  "which opcode is missing". Fix: change to
  `UnsupportedInstruction { name: &'static str }`. v0.6-IN.
- **X-register file scale** (cross-ref post-mortem A). PROGRESSED
  2026-06-14: `x_regs: Vec<Term>` no longer eagerly allocates 1024
  slots per process -- it starts at `X_REG_INITIAL = 16` and grows on
  demand (capped at `X_REG_COUNT`) via `ProcessImpl::ensure_x`. At
  Phoenix-LiveView scale (10k procs) the eager files cost ~80 MB; the
  lazy files cost ~1.3 MB for processes that stay within 16 X regs
  (the common case), a ~60x reduction on this component. The
  register-file contract (read of an unwritten valid index = nil,
  write grows the bank) is unchanged. Further narrowing (NaN-boxing /
  tagged-pointer term rep, or a scheduler-shared X array) is owned by
  `dreamvm-term` Open Questions; the storage allocation happens here.
- **v0.4 opcode coverage**: RESOLVED at v0.4 A1a-d. All 31 opcodes
  enumerated from OTP behaviour modules landed (A1a: 14 opcodes;
  A1b: 7 + bonus; A1c: 5 opcodes + apply_fun; A1d: 8 opcodes).
  Binary matching stubs (`bs_match`, `bs_start_match4`, `bs_get_tail`)
  loaded cleanly at v0.4 but returned `UnsupportedInstruction` at runtime.
  RESOLVED at v0.5 A1: real binary pattern matching landed (the
  `BinaryMatchContext` term + the `bs_match` command interpreter +
  `bs_start_match3/4`, `bs_get_tail`, `bs_get/set_position`). See the
  "v0.5 A1: real binary pattern matching" section above for what landed
  and what is deferred (non-byte-aligned results, UTF segments).
- **Cross-process `process_info` snapshot keys** (A.9 residual --
  RESOLVED for the O4a + O4b + O4c key set by observability
  O4a/O4b/O4c, ADR 0016).
  `process_info(Pid, Key)` for a *non-self* live pid now serves real
  values via the O4a introspection-signal substrate: the requester
  intercept (`try_process_info_cross_intercept`) parks the request onto
  the target's `pending_introspect` field and traps; the target's slot
  serves it at a yield-safe point (`serve_pending_introspect` at the top
  of `Dispatcher::run`) by calling the SAME `process_info_self_exec_state`
  builder the self-case uses (`serve_introspect_items`), then delivers the
  reply through the trap cell. One builder, two entry points -- OTP's
  `erts_process_info` invariant. O4a shipped `current_stacktrace`; **O4b
  added `dictionary`, `{dictionary, Key}`, `stack_size`, `catchlevel`,
  `label`, `backtrace`** -- the builder gained `y_top` (stack_size, the
  used-stack-word analogue of OTP's `STACK_START - stop`) and
  `catch_depth` (`catch_stack.len()`, the DREAM analogue of `p->catches`)
  args, threaded at both entry points; `label` reads `'$process_label'`
  from the live pdict. **O4c added `current_function`,
  `current_location`, `garbage_collection_info`** -- the function/location
  arms derive the top frame's MFA from the live `ip` + `call_stack`
  (`current_location`'s `Loc` slot is `[]`, the additive
  no-source-locations structural difference); `garbage_collection_info`
  routes via the snapshot (its `stack_size` element is the layer-7
  `y_top`) and reads the layer-6 heap counters from a
  `dreamvm_process::GcInfoSnapshot` gathered at each entry point,
  emitting the 11-key proplist in OTP's fixed order (allocator-dependent
  counts + DREAM-specific approximations documented on `GcInfoSnapshot`;
  the oracle pins keys + order + types). The builder's exec-state args
  were bundled into an `ExecStateSnapshot` struct (one cohesive borrow,
  under clippy's arg cap). The cross-intercept maps the O4b + O4c keys
  (atom form + the `{dictionary, Key}` tuple) to `IntrospectItems`;
  local keys still fall through to the layer-6 BIF. **DT-CT-3 added the
  LIST-of-keys form** `process_info(Pid, [Key, ...])` for a non-self
  target (the form `test_server:get_loc/1` uses on every CT timetrap):
  the requester classifies each key via the shared
  `key_term_to_snapshot_item` helper, resolves the LAYER-6 keys itself
  against the still-parked target (so scheduling-state keys like `status`
  observe the parked `waiting`, not the transient `running` of the serve
  slot -- OTP `erl_bif_info.c:1665` makes the same correction), and parks
  ONE `IntrospectItems::KeyList(Vec<KeyListItem>)` carrying the layer-7
  `Snapshot` markers + the pre-`Resolved` layer-6 entries. The target's
  serve point fills the snapshot slots and assembles the OTP-ordered
  `[{Key, Value}, ...]` list with `ERTS_PI_FLAG_ALWAYS_WRAP`. Before this,
  the list form fell to the empty layer-6 stub -> empty `get_loc` -> the
  CT timetrap reason rendered `{timetrap_timeout, T, []}` instead of OTP's
  `timeout`. See `docs/design/observability-o4-introspection.md`.
- **`soft_purge` / `check_process_code` live-frame correctness** (the
  audit FALSE NEGATIVE -- RESOLVED by observability O4d, ADR 0016).
  `code:soft_purge/1` and `code:purge/1` are intercepted in
  `try_intercept_code` BEFORE the synchronous `dispatch_code_bif` and
  routed through `try_purge_orchestrate`. Pass 1: resolve the old
  generation; if absent, answer synchronously; otherwise fan a
  `CheckProcessCode` request out to every other live process (parked on
  each `pending_introspect`), record the per-candidate reply cells on the
  caller's `pending_purge_scan` field, and TRAP. Each target self-serves
  at its next slot via `serve_check_process_code`, which resolves the
  old-instance `Arc<DreamModule>` from the code server and runs
  `process_has_live_frame_in_old` -- the DREAM analogue of OTP's
  `beam_bif_load.c:1175` `is_CP` loop: scan `cur_module` (OTP's `rp->i`),
  `dispatch_module`, and every `call_stack[].return_module` by
  `Arc::ptr_eq` against `entry.old`. Pass 2 (resume): collect the
  verdicts (caller scans its own frames in-hand), then `soft_purge`
  refuses (`false`) iff any process holds a live old frame, else
  `remove_old` + `true`; `purge` drives `kill_pids_in_old` over the real
  holder set + `remove_old`. A task-less process (the AC placeholder)
  never runs a slot, so the scheduler reaps its parked `CheckProcessCode`
  request as `false` so the trapped orchestrator never deadlocks. Proven
  by `dreamvm-sched/tests/purge_live_frame_oracle.rs` (the
  Phoenix-rolling-reload correctness fixture). See
  `docs/design/observability-o4-introspection.md`.
- **Long HO BIFs unyieldable + shallow closure-recursion cap** (A.18
  residual). Nested `apply_fun` is non-preemptible (correct per BIF) and
  re-entry is capped at 256, so (a) `lists:foreach`/`foldl` over a huge
  list runs to completion in one slot and stalls the scheduler -- OTP
  traps long BIFs and yields; (b) a self-recursive *closure* invoked via
  `apply_fun`/`apply/2` hits `system_limit` at 256, far shallower than
  OTP's heap recursion (normal `Call`/`CallOnly` recursion is uncapped).
  Real fix is the full `apply_fun` trampoline + BIF reduction-trapping
  (ties to the K3 reduction-accounting sub-project). v0.6-IN.
- **Supervisor `max_restarts` cascade logic unverified** (C.4 residual).
  `g1d_supervisor_restart_end_to_end` covers one restart; whether DREAM's
  supervisor self-terminates when `{intensity, period}` is exceeded is
  untested for a core OTP behaviour. The `c4_supervisor_max_restarts_
  exceeded` test is `#[ignore]`'d, blocked on the timed-`receive`
  wall-clock substrate gap (see `dreamvm-sched.md`); the ignore masks the
  unverified cascade correctness. v0.6-IN (BEAM-compat).
- **`dispatch_loop` modularization remainder** (F.1 residual). Guards /
  guards / maps / data / binary opcode groups are extracted into
  submodules (`dispatch::{guards,maps,data,binary}`; the binary group
  landed at v0.5 A1). The call / message / try-catch groups plus
  `is_function2` / `select_tuple_arity` remain in the main match because
  they thread `raise_exc!` / `cur_module` control flow. *Engineering
  reason:* no forcing function; finishing the split for its own sake is
  net-negative per simplicity.md. Continue when a v0.5 opcode addition
  forces it.
- **f16 `bs_get_float2` decode direction unmodelled.** Binary
  *construction* of 16-bit floats (`bs_create_bin` float segment, 16-bit)
  is implemented (RNE rounding resolved at H1); the *match* side --
  `bs_get_float2` extracting a 16-bit float from a binary -- is a separate
  opcode not yet dispatched. v0.6-IN. Engineering reason: no
  Phoenix/Bandit/Tracker path matches a 16-bit float segment; the WS frame
  header parse uses integer/binary sub-byte fields, not floats.

## v0.5 Phase 4 opcode + dispatch additions (iters 47-52)

Three opcode-level changes landed during the Phase 4 buildout; see
the relevant commits for diffs and per-iter context.

- **`bs_skip_utf8` (opcode 139)** -- new IR variant `BsSkipUtf8 {
  fail, ms }` and `op_bs_skip_utf8` dispatcher (iter 47, commit
  `297ada6`). Decodes one UTF-8 codepoint from a match context,
  discards the value, commits the context advance on success.
  Mirrors `get_utf8` minus the destination write; OTP's `ops.tab:1287`
  rewrite routes through `i_bs_get_utf8` with the scratch X register
  as destination, which DREAM models explicitly to avoid a
  scratch-register convention. The skip-16/32 siblings (opcodes 141 /
  143) remain deferred until the probe surfaces one.

- **`gc_bif3` (opcode 152)** -- new IR variant `GcBif3 { fail, live,
  bif, a, b, c, dst }` and `op_gc_bif3` dispatcher (iter 51, commit
  `305ad4a`). 3-argument GC-safe BIF call form. Emitted by the
  compiler for `binary_part/3` inside guards. The
  `Elixir.Logger.Formatter.beam` boot path uses it. Symmetric with
  `gc_bif1`/`gc_bif2`; `debug_assert!(!is_pdict_bif(*bif))` guard
  carried for parity. A `debug_assert!(bif_table.arity(*bif) == 3)`
  guardrail is queued in the post-iter-52 issues list.

- **`is_bitstr` opcode-129 alias** -- the `IsBitstring` lowering arm
  in `crates/dreamvm-ir/src/lower.rs` now accepts both `is_bitstring`
  (the compiler-level name) and `is_bitstr` (the older genop spelling
  in OTP 28's `genop.tab:129`). `Elixir.Regex.beam` emits the older
  name. Landed in iter 52.

- **External-fun autoload-on-miss** (iter 51). `op_call_fun`,
  `op_call_fun2`, and `apply_fun_inner` previously raised `badfun`
  when an external fun's target module wasn't in `module_table`. A
  closure `&Module.fun/Arity` references a module that may not have
  been first-touched by a regular CallExt; the autoload sweep only
  fires on direct module references. Each site now signals autoload
  (CallFun / CallFun2 via `signal_autoload` to the dispatcher;
  `apply_fun_inner` via `inline_load_module` synchronously) and
  retries before declaring badfun. The two CallFun arms have
  near-duplicate logic; a `dispatch_external_fun` helper is queued
  in `dreamvm-bif-erlang.md`'s post-iter-52 issues list (mirrors
  the architecture-follow-ups pattern of intercept-helper extraction
  noted at iter 42).

- **CallFun autoload retry preserves caller registers.** Direct
  `CallFun` / `CallFun2` now resolves the target module, including any
  `ModuleNotLoaded` autoload request, before writing closure env terms into
  `X[arity..]`. The old order made autoload retry non-idempotent for local
  closures: env[0] overwrote the fun register, so the replayed instruction
  raised `badfun(env0)`. This closed the rebar3 GAP-R2
  `{badfun,"<appdir>"}` failure in `rebar_compiler_erl:context/1`.
  Regression: `call_fun2_autoload_preserves_fun_register_before_retry`.
