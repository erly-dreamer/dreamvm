# Run untrusted BEAM scripts in `ScriptSandbox`

Evaluate compiled Erlang or Elixir rules synchronously on the calling Rust
thread with strict capability, CPU fuel, atom, and memory bounds, without a
Tokio runtime or background scheduler threads.

## Why use `ScriptSandbox`

When a Rust service evaluates user-supplied formulas, pricing rules, or
data transforms, full node capabilities are unnecessary and risky.
`ScriptSandbox` boots an isolated single-scheduler VM on DREAM's `beam-core`
profile, defaults to [`SandboxSurface::PureScript`](../reference/rust-sdk/sandbox.md),
and executes calls directly inside [`ScriptSandbox::eval_call`](../reference/rust-sdk/sandbox.md)
with deterministic preemption and cleanup.

## Minimal Cargo setup

Add `dreamvm` with default features disabled and only `beam-core` enabled:

```toml
[dependencies]
dreamvm = { version = "0.1", default-features = false, features = ["beam-core"] }
```

This profile compiles only the synchronous BEAM bytecode interpreter and
sandbox surface, keeping your binary lightweight and independent of async
executors, clustering, host I/O drivers, or the Cranelift JIT.

## Evaluate a compiled `.beam` module

Embed or load `.beam` bytes with `ScriptSandbox::builder()` and invoke an
exported function with typed Rust arguments and return values:

```rust,no_run
use dreamvm::prelude::Atom;
use dreamvm::sandbox::{SandboxSurface, ScriptEvalError, ScriptSandbox};

const PRICING_RULES_BEAM: &[u8] = &[]; // compiled `.beam` bytes

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut sandbox = ScriptSandbox::builder()
        .with_surface(SandboxSurface::PureScript)
        .with_beam_module(PRICING_RULES_BEAM)
        .build()?;

    let (tag, net, fee, total): (Atom, i64, i64, i64) =
        sandbox.eval_call("pricing_rules", "quote", (120_i64, 20_i64), 50_000)?;
    assert_eq!(tag.as_str(), "ok");
    println!("net={net} fee={fee} total={total}");

    // Infinite loops stop at the fuel budget without leaking the actor.
    let err = sandbox.eval_call::<(i64,), i64>("pricing_rules", "spin", (0_i64,), 2_000);
    assert!(matches!(err, Err(ScriptEvalError::FuelExhausted { budget_reds: 2_000 })));
    Ok(())
}
```

For a complete runnable project, see [`examples/script-sandbox/`](../../examples/script-sandbox/README.md).

## Load bundles or share a boot image

`ScriptSandboxBuilder` supports several payload sources:

- `with_beam_module` and `with_beam_modules`: load raw `.beam` payloads directly.
- `with_app_zip_bytes`: unpack all `.beam` files from an in-memory `.zip` archive.
- `with_embedded_application`: install an `EmbeddedApplication` assembled at build time.
- `with_boot_image`: reuse a `PrevalidatedBootImage` (a pre-checked, read-only
  module bundle loaded once and shared across many sandboxes) while keeping
  each sandbox's heap, atom delta, and quotas isolated.

## Grant selective capabilities

`SandboxSurface::PureScript` blocks process creation (`spawn`), messaging (`!`),
self/node identity (`self/0`, `node/0`), mutable state (`ets`, `persistent_term`,
process dictionary), host I/O (`os`, `file`, `inet`, `io`), and unsafe
`binary_to_term` atom creation.

When a workload requires more capabilities:

- Escalate to `SandboxSurface::SupervisedActors` or `SandboxSurface::StatefulIsolate`
  via `with_surface(...)`.
- Restrict callable module names via `with_allowed_modules(AllowedModules::allow_only(...))`
  or `AllowedModules::deny(...)`.
- Fine-tune individual BIF slots via `with_mask_override(...)` or supply a full
  `SandboxPolicy` with `with_policy(...)`.
- Enable eager Cranelift JIT compilation (when the `jit` Cargo feature is active)
  via `with_jit(true)`.

## Next steps

- Read the [sandbox contract](../reference/rust-sdk/sandbox.md) for all types,
  defaults, and error semantics.
- Review [trust and isolation boundaries](../concepts/trust-and-isolation.md) to
  understand what in-process isolates contain and when OS process boundaries are
  still required.
