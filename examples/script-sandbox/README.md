# Run untrusted BEAM scripts in `ScriptSandbox`

**Why this matters.** You can evaluate compiled Erlang or Elixir rules inside a
Rust application on the calling thread with zero Tokio runtime, zero background
scheduler threads, and strict capability, fuel, atom, and memory bounds.

This example embeds a small Erlang pricing module directly in a Rust binary
using only `dreamvm` with `default-features = false` and `features = ["beam-core"]`.
The dependency graph includes no `tokio`, `mio`, `corosensei`, `ring`, or C
libraries.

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
