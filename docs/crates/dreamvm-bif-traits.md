# dreamvm-bif-traits

Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The traits the `#[bif]` macro (in `dreamvm-bif-macro`) emits
generated wrapper code against. Decouples the macro from any
specific runtime crate so `dreamvm-bif-erlang` (layer 6) can host
BIFs decorated with `#[bif]` without depending on `dreamvm-interp`
(layer 7) -- which would be a layer violation and a cycle, since
`dreamvm-interp` already depends on `dreamvm-bif-erlang`.

Tiny crate by design: three traits, no concrete runtime
implementations (the only executable code is `BifProcess`'s
`setup_closure_entry` default body -- an `Ok(None)` stub fallback).
Concrete impls live in the runtime crates that consume them
(`dreamvm-interp` implements `BifProcess` and `SchedulingPolicy` for
`ProcessImpl<P>`; `dreamvm-bif-erlang::ExportRegistry` implements
`ExportLookup`).

## Design background

The `#[bif]` macro generates a per-pool monomorphized wrapper
function. The wrapper needs:

- A type for the process the BIF runs on, so it can call
  `set_exception(...)` and `charge_reductions(...)`.
- A `SchedulingPolicy` parameter so the per-pool cost-scaling
  constants (`COST_MULTIPLIER_NUMERATOR` / `_DENOMINATOR`) const-fold
  into the body.

If the macro emits absolute paths (`::dreamvm_interp::ProcessImpl
<P>`, `::dreamvm_interp::SchedulingPolicy`), every consumer crate
that wears `#[bif]` becomes a runtime dependent of `dreamvm-interp`.
For `dreamvm-bif-erlang` (layer 6 depending on layer 7) that is
cycle + layer violation; for third-party NIF crates the same
applies.

The fix: the macro emits trait bounds against the traits hosted in
this crate. Consumer crates depend on `dreamvm-bif-traits` (layer 5)
only. Runtime crates implement the traits and re-export their
concrete types.

## Scope

### Public API

```rust
pub trait ExportLookup: Send + Sync {
    fn is_exported(&self, module: &Atom, function: &Atom, arity: u32) -> bool;
    fn register_module_exports(&self, module: &Atom, exports: &[(Atom, u32)]);
    // Full function set (exported + local), the source for trace_pattern/3's
    // match count. Default no-op / 0 so empty + mock impls need not track it.
    fn register_module_functions(&self, module: &Atom, functions: &[(Atom, u32)]) {}
    fn count_matching_functions(
        &self,
        module: &Atom,
        function: Option<&Atom>, // None = {M,'_','_'}
        arity: Option<u32>,      // None = {M,F,'_'}
        include_locals: bool,    // false = global (exported), true = local/all
    ) -> usize { 0 }
}

pub trait BifProcess {
    /// The per-call process context an implementor threads into apply_fun.
    /// The interpreter sets this to `ProcessBifCtx<'a>` (a layer-7 type).
    type Ctx<'a>;
    fn set_exception(&mut self, exc: Exception);
    fn charge_reductions(&mut self, cost: u32);
    fn apply_fun(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Term, Exception>;
    /// Async trap+resume closure entry. Default `Ok(None)` -- stub
    /// impls fall back to the synchronous `apply_fun` path.
    fn setup_closure_entry(
        &mut self,
        fun_term: &Term,
        args: &[Term],
        ctx: Option<&mut Self::Ctx<'_>>,
    ) -> Result<Option<()>, Exception> { Ok(None) }
}

pub trait SchedulingPolicy: Send + Sync + 'static {
    const COST_MULTIPLIER_NUMERATOR: u32;
    const COST_MULTIPLIER_DENOMINATOR: u32;
}
```

`ExportLookup` is the per-Scheduler view of the loaded-module export
table that `erlang:function_exported/3` queries, and (via the
`*_functions` methods) the full function set `erlang:trace_pattern/3`
enumerates for its match COUNT -- the exported subset for the default
`global` scope, all functions for `[local]` / `[call_count]`. It lives
here (layer 5) so `dreamvm-process` (layer 6) can hold an
`Arc<dyn ExportLookup>` without depending on `dreamvm-bif-erlang` (a
same-layer dep that the layer rule forbids);
`dreamvm-bif-erlang::ExportRegistry` is the concrete impl.

`BifProcess` is the per-call hook surface the macro-generated wrapper
invokes around the user body: `charge_reductions` runs *before* the
body (after argument extraction), `set_exception` runs *after* the
body on the error path, and `apply_fun` / `setup_closure_entry` are
called by higher-order BIF bodies during their own execution.
`SchedulingPolicy` mirrors the same-named trait in `dreamvm-interp`
(which provides a blanket impl); the duplication exists so the macro
doesn't need to reach into `dreamvm-interp`.

`EnvBifRegistration` is the link-time inventory row for a
`#[bif(wants_env = true)]` declaration. Its function pointer and runtime cost
fields feed process-aware dispatch. Its cold metadata, declaring Cargo package,
and Rust module path let the executable composition root report exactly which
environment-aware declarations were linked without invoking a body. This crate
owns only the one inventory pole; it does not compose the executable-wide
census.

`apply_fun` (added at v0.4 P3) is the trait indirection that lets
layer-6 higher-order BIFs (`lists:map/2`, `maps:fold/3`, ETS
`foldl/3`/`foldr/3`) invoke user-supplied fun values without
depending on `dreamvm-interp` (which would be a layer-6 -> layer-7
inversion). `dreamvm-interp::ProcessImpl<P>` provides the concrete
implementation.

### The `Ctx` generic associated type (F.3)

`apply_fun` carries an `Option<&mut Self::Ctx<'_>>`. The interpreter
sets `type Ctx<'a> = ProcessBifCtx<'a>`, the per-process context that
funs invoked from HO BIFs need so they can re-enter the dispatch loop
and reach `spawn`/`send`/`self`/ETS/HO `lists:*`/`maps:*`.

This was previously a separate `BifCtx` trait whose one method
returned a type-erased `*mut ()` raw pointer; `ProcessImpl<P>::apply_fun`
recovered the `&mut ProcessBifCtx<'_>` from it inside an `unsafe` block.
The erasure existed only because layer 5 could not name the layer-7
`ProcessBifCtx<'a>` and `Any` requires `'static` (the `'a` ruled it
out). That was the ADR 0009 feature-gated-unsafe deviation for this
crate's consumers. F.3 replaces it with the `Ctx<'a>` generic
associated type: layer 5 names the layer-7 context through the GAT, the
HO BIF crates thread `Option<&mut P::Ctx<'_>>` generically, and the
interpreter's `dreamvm-interp` crate is back to `#![forbid(unsafe_code)]`.
The `BifCtx` trait and the raw-pointer hatch are deleted.

HO BIF dispatch tables (`dreamvm-bif-lists`, `dreamvm-bif-maps`,
`dreamvm-ets`) consequently expose a *generic* `dispatch<P: BifProcess>`
rather than a `dyn BifProcess` + `fn`-pointer registry: a GAT makes
`BifProcess` non-object-safe, and the interp monomorphizes the dispatch
at its single call site where the concrete `P` is known.

### `Env` and the NIF-1 privileged verbs (v0.7)

`Env<'e, 'a, Proc: BifProcess>` (`src/env.rs`) is the native-BIF call context
of the NIF-1 boundary (ADR 0025). It is a plain forwarder over
`(proc: &'e mut Proc, ctx: &'e mut Proc::Ctx<'a>, caller: Pid)` -- the exact
parts a `#[bif(wants_process = true)]` wrapper already holds -- and exposes:
reduction charging (`charge`), exception recording (`set_exception`),
self-identity (`self_pid`, read from the stored `caller`), the yield check
(`should_yield`), `apply` (re-enter dispatch for a user fun, the
`self.proc.apply_fun(.., Some(&mut *self.ctx))` disjoint split borrow), and the
cross-process verbs `send` / `link` / `unlink` / `monitor` / `demonitor` /
`send_exit`.

The verbs are DEFAULTED methods ON `BifProcess`, not methods on `Env`, because
at layer 5 `Proc::Ctx<'a>` is an OPAQUE associated type -- `Env` cannot name its
`ProcessTable` or call `.deliver_send`. Only `dreamvm-interp` (which sets
`Ctx = ProcessBifCtx`) can drive a verb; it overrides each one to route through
`ctx.table` using the process's own `self.pid` as caller. Every verb has a
default (`Ok(())` / `false` / `None` / no-op) so the ~10 non-interpreter
`BifProcess` stubs (test mocks, the macro compile-pass fixtures) keep compiling
untouched. This is the same layering trick as the F.3 GAT: layer 5 names the
layer-7 effect surface through the trait without a layer inversion. The shape
was compile-proved on `perf/nif1-env-prototype` (borrow structure + the
two-lifetime `apply` split) before it shipped here.

Zero-added-cost: `Env` is two references + a `Pid`; `new` is a field move the
optimizer erases; every method is `#[inline]`. Pure BIFs construct no `Env`
(the macro selects the fast entry statically). Term construction is ambient (no
`heap()` method). The whole surface is DORMANT until NIF-2+ consumers build an
`Env`; the interp routing is covered by the wiring test
`env_verbs_route_through_process_impl_into_the_table` in `dreamvm-interp`.

`spawn` is deliberately NOT a verb: native-process spawn semantics (MFA vs
native closure, run-queue fairness) belong to the NativeProcess process-tier
chunk (substrate change #3 in `docs/perf/experiments/nif-abi.md`), which has no
NIF-1 consumer and no settled shape -- a spawn verb now would be a costume.

Application-environment reads return `Result<Option<Term>,
AppEnvLookupError>`. `Ok(None)` means the key is genuinely unset. Atom-table,
ETS, and runtime-context failures remain errors, with their concrete cause
available through the opaque lookup error's source chain.

`NativeSpawner` is a separate object-safe hook used only by
`dreamvm:spawn_native/2,3`. Its request and reply carry `OffHeapTerm`, making
the scheduler-channel ownership boundary explicit while preserving the exact
BEAM initialization reason. The trait does not know about typed codecs or ETF;
the host-runtime registration adapter owns that policy.

### Out of scope

#### Out of domain

- **Concrete implementations.** `dreamvm-interp::ProcessImpl<P>`
  impls `BifProcess`; `dreamvm-interp::LatencyPolicy` impls
  `SchedulingPolicy` (via blanket on the interp trait);
  `dreamvm-bif-erlang::ExportRegistry` impls `ExportLookup`. The
  traits crate stays free of runtime dependencies beyond
  `dreamvm-error` (for `Exception`), `dreamvm-term` (for `Term`), and
  `erly-symbols` (for the canonical `Atom` identity).
- **BIF dispatch table.** `dreamvm-bif-erlang::BifTable` is the
  registry; this crate doesn't enumerate BIFs.

#### Deferred

- **Additional trait surface for process BIFs.** B3c (process BIFs)
  may need methods on `BifProcess` for mailbox push, link table
  mutation, monitor table mutation, etc. The exact surface is
  decided in B3c when the consumers exist; v0.2 lands the minimal
  set the macro currently emits against.

- **Reduction-cost model (engineering reason: cross-crate sub-project).**
  The full OTP-faithful reduction-accounting model is a single coherent
  sub-project spanning interp, sched, gc, and the BIF surface. It is
  deferred as a set rather than approximated piecemeal in this crate's
  cost API, because a half-built cost model that scales the wrong number
  on the wrong path is worse than the current honest-but-coarse one: it
  reads as correct while diverging from C BEAM on reduction-sensitive
  observables (yield timing, `process_info(reductions)`). The other
  reduction items across the workspace (sched/gc/crypto/ir) are deferred
  with the same reasoning, so they land together against one design.

  The trait's current cost surface (`SchedulingPolicy::COST_MULTIPLIER_*`
  plus the single `charge_reductions(cost)` the macro emits) intentionally
  does NOT model the following OTP semantics. They are the design surface
  of the deferred sub-project and are recorded here so the future work
  starts from a settled target rather than re-deriving it:

  - **Pre-charge, not post-charge.** C BEAM charges the body-BIF base
    reduction BEFORE invoking the body: `c_p->fcalls = FCALLS - 1`
    executes ahead of `result = (*bf)(...)` on every path, including the
    error and trap paths. DREAM's macro emits `charge_reductions(__cost)`
    after argument extraction but the *base* call cost is not separated
    from the per-BIF variable cost, and the ordering relative to the body
    is not the pre-charge OTP performs. The observable divergence is at
    the last-reduction boundary (whether the BIF runs or context-switches
    first). OTP source: `erts/emulator/beam/emu/bif_instrs.tab:227-246`
    (`c_p->fcalls = FCALLS - 1;` before the call); `erts/emulator/beam/
    bif.h:230-233` (`BIF_ERROR` sets `freason`, returns `THE_NON_VALUE`,
    and does NOT touch `fcalls` -- the error path keeps the pre-charged
    base cost, it is not refunded).

  - **Guard-BIF vs body-BIF base cost.** Guard BIFs are free: C BEAM's
    `CALL_GUARD_BIF` restores `c_p->fcalls = FCALLS` with no decrement,
    while body BIFs pay the `-1` base. This is an opcode-level distinction
    (which dispatch path invokes the BIF -- `GcBif*`/guard vs
    `CallExt*`/body), NOT a property of the BIF or a multiplier value.
    The trait currently has no `is_guard` flag and no base-cost hook; the
    intended shape is a `charge_bif_call_base(is_guard: bool)` method that
    is a no-op for guard and decrements one for body, called at the
    dispatch site (not inside the macro wrapper, which cannot know which
    opcode reached it). OTP source: `erts/emulator/beam/emu/
    bif_instrs.tab:34-61` (guard, `c_p->fcalls = FCALLS`, no decrement)
    vs `:246` (body, `FCALLS - 1`); per-call decrement in
    `erts/emulator/beam/emu/macros.tab:154-165` (`DISPATCH` does `FCALLS--`).

  - **The `COST_MULTIPLIER_DENOMINATOR = 0` "free BIF" sentinel conflates
    two things.** Zeroing the denominator currently means "free BIF", but
    guard/body is the opcode-level distinction above -- not a multiplier
    property. A zero denominator also zeroes the variable
    `BUMP_REDS`-equivalent costs, which is wrong: pool scaling should
    apply only to the variable per-work cost, never to the fixed base 0/1.
    The intended shape removes the sentinel and handles guard/body via the
    `charge_bif_call_base` hook above, leaving the multiplier to scale only
    `BUMP_REDS`-equivalent work. OTP source: `erts/emulator/beam/emu/
    bif_instrs.tab:34-61`; `erts/emulator/beam/erl_vm.h:53`
    (`CONTEXT_REDS 4000`, the reduction budget the scaling targets).

  - **No yield/trap return convention.** `BifProcess::apply_fun` (and the
    macro wrapper's `Term`/`NON_VALUE` convention) has no channel for a
    BIF to yield or trap back to Erlang mid-execution. C BEAM long-running
    BIFs trap by setting `freason = TRAP` and returning `THE_NON_VALUE`;
    the dispatch loop tests for the trap bit after the call and reschedules
    via the continuation pointer rather than treating `NON_VALUE` as an
    exception. DREAM currently bounds long HO-BIF recursion with a depth
    cap (`APPLY_FUN_MAX_DEPTH`, a crash-to-typed-error guard), which is a
    correctness bound, not yield fidelity. The intended shape replaces the
    bare `Term`/`Result<Term, Exception>` convention with a three-way
    `BifOutcome` (`Return(Term)` / `Exception(Exception)` / `Yield(..)`)
    that the interp dispatch loop pattern-matches. OTP source:
    `erts/emulator/beam/error.h:182` (`TRAP` bit, `1 << EXC_OFFSET`);
    `erts/emulator/beam/emu/bif_instrs.tab:260-303` (dispatch-loop trap
    check and reschedule); `erts/emulator/beam/bif.h` (`ERTS_BIF_YIELD*`
    trap macros).

  This is the v0.6 substrate work item for scheduler fairness. When the
  sub-project lands, these become the acceptance target for this crate's
  cost API. Until then the trait keeps the coarse single-charge surface,
  which is honest about being approximate rather than silently wrong on a
  per-path basis.

## Dependencies

- `dreamvm-term` -- for the `Term` type referenced in macro output.
- `dreamvm-error` -- for `Exception` referenced in `BifProcess::set_exception`.
- `erly-symbols` -- for the canonical `Atom` identity the
  `ExportLookup` trait keys on (interned, pointer-hashed per ADR 0004;
  DREAM wraps but never forks this type).

No other dreamvm-* deps; no external deps.

## Performance budget

Not applicable. This crate defines traits only; it contains no runtime
code. The cost of trait method dispatch appears in the implementing
crates (`dreamvm-interp` for `BifProcess`; monomorphized away for
`SchedulingPolicy` via `const` associated items).

## Tests

Trait crates with no implementations have minimal test surface. The
real coverage is via consumers (`dreamvm-interp` impl + `dreamvm-bif-erlang`
applications) and the macro's compile-pass test in
`dreamvm-bif-macro/tests/compile_pass/wants_process.rs` (run by
`dreamvm-bif-macro/tests/macro_tests.rs`), which exercises the
generated wrappers against stub `BifProcess` / `SchedulingPolicy`
impls.

## Runtime stance

Sans-io. No tokio. No async. No I/O. The traits describe per-call
hooks; the impls are runtime crates that have their own I/O posture.

## Open questions

- **Trait surface evolution** -- B3c shipped; `BifProcess` grew the
  `apply_fun` surface at P3 (v0.4). Further growth (e.g. `charge_bif_call_base`
  for the deferred reduction-cost model) lands per-method when a consumer
  surfaces. See the reduction-cost deferred section above for the v0.6
  sub-project target.

## Definition of done

ADR 0005's 7-item checklist: Z3 walk clean.
v0.2 ship criteria:

- Traits defined with the shape above (`ExportLookup`, `BifProcess`,
  `SchedulingPolicy`).
- `dreamvm-interp::ProcessImpl<P>` impls `BifProcess` (lands with B3a).
- `dreamvm-bif-erlang` BIFs wear real `#[bif]` and produce wrappers
  that compile against the trait bounds (lands with B3b).
- `cargo xtask check-layers` clean.
- BIF differential oracle (`crates/dreamvm-bif-erlang/tests/oracles/
  bif_oracle.toml`) passes with no value drift.
