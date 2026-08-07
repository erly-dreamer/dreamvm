# Native module export

Status note (currentness): Layer 1 (the `#[bif]`-under-any-module-name dispatch
spine) and the Layer 3 companion-`.beam` pattern are both exercised in
production by `dreamvm-liveview` and `dreamvm-tokenboard`. The general Layer 2
code-server advertisement remains designed-but-unimplemented for arbitrary
native-exported modules, exactly as the doc predicts ("lands when a consumer
exercises it"). A narrow, capability-gated Layer 2 slice has since landed for
the `dreamvm_test` BEAM test veneer under
[ADR 0036](../../decisions/0036-biftable-capability-axis.md): `code:ensure_loaded/1`
and `code:is_loaded/1` answer for `dreamvm_test` on a test-capable VM via a
small native test-module registry, and `{error, nofile}` / `false` on production
(see [beam-test-veneer.md](../testing/beam-test-veneer.md)). The general
inventory-populated registry plus `module_info/0,1` synthesis that this design
scopes remains open. Design content below is unchanged.

An Erlang-visible module whose functions dispatch to a Rust implementation.
This is the inverse of typed imports (`#[beam_module]` +
`#[import]`, [docs/reference/rust-sdk/imports.md](../../reference/rust-sdk/imports.md)):
imports let Rust call a BEAM module through a normal Rust signature; native
module export lets BEAM code call a Rust implementation through a normal
`Module:Function/Arity` surface.

The consumers that force the design are behaviour-shaped: a framework holds a
module atom and invokes callbacks on it (`apply(View, mount, [...])`,
`gen_event` handlers, `Ecto.Type` impls, testing doubles, and the Rust
LiveView adapter in [rust-liveview.md](../rust-liveview.md)). The app developer
writes no Erlang or Elixir; the module is *fully* backed by Rust.

## What already exists

The dispatch spine is already in place. A `#[bif]` registration is keyed by
`(module, function, arity)` with **no restriction on the module name**:

- Registration: `#[bif]` submits a `BifRegistration` through `inventory`
  (`crates/dreamvm-error/src/lib.rs`, `inventory::collect!`);
  `BifTable::new` collects them into a `(module, function, arity)` map
  (`crates/dreamvm-bif-erlang/src/dispatch.rs`, `by_mfa`).
  `dreamvm-tokenboard` registers under `"Elixir.ExTokenize"` today.
- Static calls: the IR lowerer resolves cross-module `call_ext` to a
  `BifRef` at lowering time through the `BifResolver` trait
  (`crates/dreamvm-ir/src/lower.rs`).
- Dynamic calls: `apply/3` funnels through `dispatch_resolved_mfa`
  (`crates/dreamvm-interp/src/lib.rs`), which tries the intercept chain and
  the BIF table **before** user-module dispatch. The funnel's autoload gate
  explicitly exempts native-only modules: "Native-only DREAM modules with no
  BEAM file also retain their existing behavior; there is no load
  transaction to run."
- Introspection: `erlang:function_exported/3` returns `true` for any
  registered BIF regardless of module name
  (`crates/dreamvm-bif-erlang/src/process.rs`, `bif_function_exported`,
  mirroring OTP `bif.c` `erts_is_builtin` + code-table order). Framework
  guards like Elixir's `function_exported?(mod, :callback, arity)` therefore
  already pass for a BIF-only module.

`register_nif_interception!`
(`crates/dreamvm-code-server/src/nif_interception.rs`) is **not** this
primitive: it exists to make an unchanged Hex NIF *wrapper* module commit
(fake `load_nif`, wrapper-load gating via
`BifTable::require_wrapper_module`). A native-exported module owns its name
outright, has no wrapper `.beam`, and must never be routed through the
wrapper gate.

There is no public runtime module synthesis: the loader builds modules only
from parsed `.beam` bytes (`crates/dreamvm-loader/src/lib.rs`,
`build_module_repr`), and in-memory `DreamModule` construction is test-only.
The primitive deliberately does not add one.

## The primitive

Three layers; the first exists, the second is a small addition, the third is
a documented pattern rather than a mechanism.

### Layer 1 (exists): `#[bif]` under the exported module name

A Rust crate exports a module by registering its functions:

```rust
#[bif(module = "Elixir.MyApp.Sampler", name = "sample", arity = 2, cost = 10)]
fn sample(population: u64, seed: Bytes) -> Result<Term, Exception> { ... }
```

Everything a synchronous, decoded-argument, encoded-return callback needs is
already specified by the `#[bif]` contract
([docs/reference/rust-sdk/env-and-suspend.md](../../reference/rust-sdk/env-and-suspend.md)):
`wants_env` for non-suspending process effects (send, timers, self pid),
`schedule = "dirty_cpu"/"dirty_io"` for bounded blocking work, trap returns
for genuinely asynchronous completion, panic containment as
`error:rust_panic`. Statefulness follows the behaviour-callback shape: state
travels through arguments and return values owned by the BEAM caller, or as
a `#[resource]` handle embedded in those terms. A callee that owns its own
state across calls is a process, not a module export — use the native
service tiers ([docs/reference/rust-sdk/process-homes.md](../../reference/rust-sdk/process-homes.md)).

No macro sugar is added yet. A `#[native_module("Elixir.MyApp.Sampler")]`
module-level wrapper that stamps `module =` onto contained `#[bif]` items is
mechanical and can follow when a second consumer wants it; the LiveView
adapter registers a handful of dispatch functions and does not need it.

### Layer 2 (gap): code-server advertisement

A BIF-only module is callable and `function_exported/3`-visible, but it is
not *loaded*: `code:is_loaded/1` returns `false`, `code:ensure_loaded/1`
tries to fetch a `.beam` and fails, and `module_info/0,1` is undefined.
Elixir framework code frequently guards with `Code.ensure_loaded?/1`
(which calls `code:ensure_loaded/1`), so this gap breaks real consumers even
though direct calls work.

The addition: a native-module registry on the code server, populated from
the same inventory pass that builds the BIF table.

- A crate declares the exported module once (name + optional behaviour
  list). The declaration is data, not a callable.
- `code:ensure_loaded/1` and `code:is_loaded/1` answer as for a preloaded
  module (OTP shape: `{module, M}` / `{file, preloaded}`), routed where the
  existing `try_intercept_code` paths resolve module state.
- `M:module_info/0,1` is synthesized: `exports` from a BIF-table scan for
  the module name (plus the `module_info/0,1` entries themselves),
  `attributes` carrying the declared behaviours, `module` the atom. This
  lives beside the existing code intercepts rather than in a loadable
  module image.
- `code:delete/1` and `code:purge/1` treat the module as preloaded (not
  deletable). Native code has no old/current generation; hot replacement of
  the Rust side is a rebuild, exactly as for every other native surface
  (see the rollout acceptance scenario,
  [docs/reference/rust-sdk/acceptance.md](../../reference/rust-sdk/acceptance.md)).

Collision rule: loading a real `.beam` with the same name as a
native-exported module is rejected loudly at load time. Silent shadowing is
the failure mode to avoid — the BIF table would preempt some calls
(`dispatch_resolved_mfa` tries BIFs first) while lowering-time resolution of
other calls could reach the loaded bytecode, splitting the module's
identity. The reverse order (BIF registration for an already-loaded module)
is exactly the NIF-interception scenario and stays owned by
`register_nif_interception!`.

Layer 2 is not needed by the first consumer (the LiveView adapter reaches
its dispatch module through compiled `call_ext` from DREAM-shipped BEAM
code, never through `Code.ensure_loaded?`), so it lands when a consumer
exercises it — but it is scoped here because "module exists but is not
loaded" is a coherence bug every future consumer would trip over.

### Layer 3 (pattern): a companion `.beam` for closure-minting

DREAM has no native closures: Rust cannot fabricate a BEAM fun. A behaviour
whose *contract* includes funs in returned terms (LiveView's
`%Rendered{dynamic: fun/1}` is the motivating case) cannot be exported by
BIFs alone. The pattern is a small DREAM-shipped Erlang module — committed
source plus a `.beam` fixture compiled against the `mise.toml`-pinned OTP,
following `crates/dreamvm-sched/sources/` — whose only jobs are:

- mint closures that re-enter the Rust dispatch surface with their captured
  terms, and
- perform behaviour-glue calls that must originate from BEAM code.

The companion may be Erlang or Elixir; write it in the language its readers
live in, and keep its framework calls runtime-only so the fixture compiles
with the pinned toolchain alone (no dependency tree at regeneration time).
The LiveView adapter is Elixir without `use Phoenix.LiveView` for exactly
that reason. The companion is part of the exporting crate, not of the app.

## Rejected alternative: generated stub modules

Generating Erlang stub source (`Module:F(A...) ->
dreamvm_native_export:dispatch(...)`) and compiling it at boot through
`Node::compile_and_load` was considered and rejected as the primitive:

- it requires the Erlang compiler in every runtime profile that uses an
  exported module (the minimal profile does not carry it);
- it moves module identity to boot time, where the BIF table already owns
  it at link time;
- stub indirection buys only `module_info`/`ensure_loaded` coherence, which
  Layer 2 provides without a compile step.

Runtime stub generation remains a userland option on existing seams for
one-off cases; nothing in this design blocks it.

## What is deliberately out of scope

- **Hot-swapping the Rust implementation.** Native code updates ship as new
  executables (the rollout scenario). No old/current generation for native
  exports.
- **Per-instance modules.** Dynamic module names minted at runtime are a
  different primitive (and almost always a process in disguise).
- **A hostile-tenant boundary.** Exported modules run in-process under the
  per-crate-tier trust model
  ([docs/stewardship/trust-model.md](../../stewardship/trust-model.md)).
