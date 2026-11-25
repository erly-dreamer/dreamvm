# Run untrusted BEAM scripts in `ScriptSandbox`

**Why this matters.** When a Rust service evaluates user-supplied formulas,
pricing rules, or data transforms, you want strict limits on what that code can
touch and how much CPU or memory it can spend. `ScriptSandbox` runs compiled
Erlang or Elixir modules synchronously on the calling Rust thread with
explicit capability allowlists plus hard CPU fuel, atom, and memory bounds.

This example embeds a small Erlang pricing module directly in a Rust binary
using DREAM's lightweight `beam-core` profile
(`default-features = false, features = ["beam-core"]`).

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`fixtures/pricing_rules.erl`](fixtures/pricing_rules.erl) | **BEAM Domain Code** | Erlang pricing rules plus test functions (`spin/1`, `try_binary_bomb/1`) that exercise sandbox limits |
| [`src/main.rs`](src/main.rs) | **DREAM / Host Entrypoint** | Configures `ScriptSandbox` (`SandboxSurface::PureScript`) and invokes the Erlang rules from Rust |
| [`fixtures/pricing_rules.beam`](fixtures/pricing_rules.beam) | **Compiled Fixture** | Precompiled BEAM bytecode embedded into the Rust binary |
| [`tests/smoke.rs`](tests/smoke.rs) | **Test Scaffolding** | Copies the built binary into a clean directory and verifies exact sandbox output |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Minimal manifest enabling only `dreamvm`'s `beam-core` profile |

## What it checks

1. Evaluates `pricing_rules:quote/2` and `pricing_rules:fib/1` under
   `SandboxSurface::PureScript` and decodes typed Rust results.
2. Verifies `os:cmd/1` and `erlang:self/0` fail under `PureScript` both from
   compiled bytecode and from direct `eval_call`.
3. Bounds an infinite loop (`pricing_rules:spin/1`) with `max_fuel_reds`,
   returning `ScriptEvalError::FuelExhausted`.
4. Bounds a 1 MiB binary allocation (`pricing_rules:try_binary_bomb/1`) against
   a 256 KiB binary quota, returning `ScriptEvalError::MemoryQuotaExceeded`.

## Run it

```console
mise exec -- cargo run --manifest-path examples/script-sandbox/Cargo.toml
```

Expected output:

```text
quote: tag=ok net=100 fee=10 total=110
fib(20): 6765
os:cmd blocked: true
self() blocked: true
direct erlang:self blocked: true
infinite loop bounded: true
binary bomb bounded: true
```

Run the hermetic clean-directory smoke test:

```console
mise exec -- cargo test --frozen --manifest-path examples/script-sandbox/Cargo.toml
```
