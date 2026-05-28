# dreamvm-bif-traits

Status: ready
Milestone: v0.2; v0.4 (P3 apply_fun added to BifProcess trait; F.3 Ctx GAT replaces the BifCtx raw-pointer hatch)
Layer: 5 (see `crates/xtask/src/main.rs::layer_map`)

## What this crate is

The traits the `#[bif]` macro (in `dreamvm-bif-macro`) emits
generated wrapper code against. Decouples the macro from any
specific runtime crate so `dreamvm-bif-erlang` (layer 6) can host
BIFs decorated with `#[bif]` without depending on `dreamvm-interp`
(layer 7) -- which would be a layer violation and a cycle, since
`dreamvm-interp` already depends on `dreamvm-bif-erlang`.

Tiny crate by design: two traits, no implementations. Concrete impls
live in the runtime crates that consume them (`dreamvm-interp`
implements both for `ProcessImpl<P>`).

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
}

pub trait SchedulingPolicy: Send + Sync + 'static {
    const COST_MULTIPLIER_NUMERATOR: u32;
    const COST_MULTIPLIER_DENOMINATOR: u32;
}
```

`BifProcess` is the per-call hook surface the macro-generated
wrapper calls after the user body returns. `SchedulingPolicy`
mirrors the same-named trait in `dreamvm-interp` (which provides a
blanket impl); the duplication exists so the macro doesn't need to
reach into `dreamvm-interp`.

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

### Out of scope

#### Out of domain

- **Concrete implementations.** `dreamvm-interp::ProcessImpl<P>`
  impls `BifProcess`; `dreamvm-interp::LatencyPolicy` impls
  `SchedulingPolicy` (via blanket on the interp trait). The traits
  crate stays free of runtime dependencies beyond `dreamvm-error`
  (for the `Exception` type) and `dreamvm-term` (transitively).
- **BIF dispatch table.** `dreamvm-bif-erlang::BifTable` is the
  registry; this crate doesn't enumerate BIFs.

#### Deferred

- **Additional trait surface for process BIFs.** B3c (process BIFs)
  may need methods on `BifProcess` for mailbox push, link table
  mutation, monitor table mutation, etc. The exact surface is
  decided in B3c when the consumers exist; v0.2 lands the minimal
  set the macro currently emits against.

## Dependencies

- `dreamvm-term` -- for the `Term` type referenced in macro output.
- `dreamvm-error` -- for `Exception` referenced in `BifProcess::set_exception`.

No erly deps; no other dreamvm-* deps; no external deps.

## Performance budget

Not applicable. This crate defines traits only; it contains no runtime
code. The cost of trait method dispatch appears in the implementing
crates (`dreamvm-interp` for `BifProcess`; monomorphized away for
`SchedulingPolicy` via `const` associated items).

## Tests

Trait crates with no implementations have minimal test surface. The
real coverage is via consumers (`dreamvm-interp` impl + `dreamvm-bif-erlang`
applications) and the macro's compile-pass tests in
`dreamvm-bif-erlang/tests/compile_pass/`.

## Runtime stance

Sans-io. No tokio. No async. No I/O. The traits describe per-call
hooks; the impls are runtime crates that have their own I/O posture.

## Open questions

- **Trait surface evolution.** When B3c lands the process BIFs, the
  surface `BifProcess` exposes will likely need to grow (mailbox
  push, signal delivery, link/monitor mutations). The growth path:
  add methods to `BifProcess` here (additive, no breaking impact),
  then `dreamvm-interp::ProcessImpl<P>` impls the new methods. The
  shape decisions land per-method when the consumer surfaces.

## Definition of done

ADR 0005's 7-item checklist: Z3 walk clean.
v0.2 ship criteria:

- Two traits defined with the shape above.
- `dreamvm-interp::ProcessImpl<P>` impls `BifProcess` (lands with B3a).
- `dreamvm-bif-erlang` BIFs wear real `#[bif]` and produce wrappers
  that compile against the trait bounds (lands with B3b).
- `cargo xtask check-layers` clean.
- BIF differential oracle (`crates/dreamvm-bif-erlang/tests/oracles/
  bif_oracle.toml`) passes with no value drift.
