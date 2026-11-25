# Run Erlang pricing rules in `ScriptSandbox`

**Why this matters.** Keep pricing rules in Erlang and call them from Rust
with a budget for each evaluation. This example embeds compiled Erlang code
in a Rust binary and runs it on the calling thread using DREAM's `beam-core`
profile.

Within the Rust process, `ScriptSandbox` limits which operations the script
can call, how much BEAM work it can do (measured in reductions), and the
memory charged to the isolate. For kernel-enforced isolation, use a separate
process with OS sandboxing as described in
[Trust and isolation](../../docs/concepts/trust-and-isolation.md#hardware-and-os-boundaries).

## File Map

| File | Role | What it contains |
| --- | --- | --- |
| [`fixtures/pricing_rules.erl`](fixtures/pricing_rules.erl) | **BEAM Domain Code** | Erlang pricing rules plus test functions (`spin/1`, `try_binary_bomb/1`) that exercise sandbox limits |
| [`src/main.rs`](src/main.rs) | **DREAM / Host Entrypoint** | Configures `ScriptSandbox` (`SandboxSurface::PureScript`) and invokes the Erlang rules from Rust |
| [`fixtures/pricing_rules.beam`](fixtures/pricing_rules.beam) | **Compiled Fixture** | Precompiled BEAM bytecode embedded into the Rust binary |
| [`tests/smoke.rs`](tests/smoke.rs) | **Test Scaffolding** | Runs a copy of the binary in a clean directory with its environment cleared, then checks its exit status and output |
| [`Cargo.toml`](Cargo.toml) | **Build Scaffolding** | Minimal manifest enabling only `dreamvm`'s `beam-core` profile |

## What it checks

1. Evaluates `pricing_rules:quote/2` and `pricing_rules:fib/1` under
   `SandboxSurface::PureScript` and decodes typed Rust results.
2. Checks that Erlang wrappers calling `os:cmd/1` and `erlang:self/0` raise
   `error:undef`. A direct Rust `eval_call` to `erlang:self/0` returns
   `ScriptEvalError::Undef`.
3. Stops an infinite loop (`pricing_rules:spin/1`) when it uses up its
   reduction budget, returning `ScriptEvalError::FuelExhausted`.
4. Rejects a 1 MiB binary allocation (`pricing_rules:try_binary_bomb/1`)
   under a 256 KiB binary quota, returning
   `ScriptEvalError::MemoryQuotaExceeded`.

## Run it

Run the example from the repository root.

```console
mise exec -- cargo run --locked --manifest-path examples/script-sandbox/Cargo.toml
```

On success, the example prints the following lines.

```text
quote: tag=ok net=100 fee=10 total=110
fib(20): 6765
os:cmd blocked: true
self() blocked: true
direct erlang:self blocked: true
infinite loop bounded: true
binary bomb bounded: true
```

The example exits with a nonzero status if a result or error differs from
the expected outcome. Run the smoke test from the same directory.

```console
mise exec -- cargo test --locked --manifest-path examples/script-sandbox/Cargo.toml
```

After editing `fixtures/pricing_rules.erl`, regenerate the embedded bytecode
from the repository root before rerunning the example. This uses the pinned
Erlang compiler and updates the fixture's provenance record.

```console
mise exec -- cargo xtask gen-fixtures
```
