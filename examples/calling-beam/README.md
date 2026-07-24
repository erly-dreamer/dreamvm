# Call Erlang and Elixir functions from Rust

This example is a Rust program that calls into BEAM code and gets values back.
It walks through four things in order:

1. calling library functions that already exist in the runtime;
2. calling a module of your own through a typed import, so the call site has an
   ordinary Rust signature;
3. making that same call from each of the three Rust process homes;
4. seeing what each kind of failure looks like as a typed Rust value.

The other direction — BEAM code calling Rust — is the
[native extension example](../native-extension/). Most real applications do
both; [embedded rules](../embedded-rules/) and
[embedded Elixir](../embedded-elixir/) show the round trip.

## Run it

OTP and Elixir come from filesystem roots, so there is no build step of its
own. From the repository root:

```console
mise install
DREAM_OTP_ROOT="$(mise where erlang)" \
DREAM_ELIXIR_ROOT="$(mise where elixir)" \
cargo run --manifest-path examples/calling-beam/Cargo.toml
```

Expected output:

```text
1. call code you did not write
   lists:seq(1, 5) = [1, 2, 3, 4, 5]
   Elixir.String.upcase("dream") = "DREAM"
   Elixir.Enum.join([1,2,3], "-") = "1-2-3"
42
   Elixir.IO.inspect(42) wrote the line above and returned 42
2. call a module you compiled into this VM
   Orders.total(1000, 150) = Total { cents: 850 }
3. the same import from three process homes
   host thread      = Total { cents: 850 }
   async process    = Total { cents: 850 }
   scheduler fiber  = Total { cents: 850 }
   Node::eval_mfa   = Total { cents: 850 }
4. what failure looks like
   raised     -> ImportError::Raised(error)
   timed out  -> EvalError::Timeout
   bad name   -> EvalError::InvalidModuleName
   the Rust program is still running
shutdown: Drained
```

The bare `42` is Elixir writing to this program's stdout. `IO.inspect/1` writes
through its group leader, which is the host process's stdout, and returns its
argument — so a BEAM function's side effects are as real as its return value.

The same walkthrough is an automated test that checks the output above exactly:

```console
mise exec -- cargo test --manifest-path examples/calling-beam/Cargo.toml
```

The package has one dependency, `dreamvm-native`, with its default `beam`
feature. Nothing else is needed to call BEAM code from Rust.

## What to read

Read [`src/main.rs`](src/main.rs) top to bottom; it is one file, and each
section is a function named after what it teaches.

Two details are worth pausing on:

- `VmConfig::new()` starts with an **empty BEAM code path**. It can execute
  bytecode but has no modules to execute. `library_dirs` is what makes `lists`,
  `Elixir.String`, and the rest reachable. A distributable binary swaps the
  filesystem roots for `RuntimeBundle::elixir` or is assembled with
  `dreamvm build`; the call sites do not change.
- Every call runs in its own throwaway BEAM process. That is why a raise in
  BEAM code arrives as a Rust `Err` instead of taking the program down, and why
  every call requires an explicit timeout.

Section 2 compiles its Elixir module at runtime with `Code.compile_string/1`
only so this example stays self-contained. A real application ships
already-compiled `.beam` files and skips that step.

## Current limitation

A function implemented by the VM itself rather than in BEAM bytecode — most of
the `erlang` module, such as `erlang:atom_to_list/1` — cannot currently be the
direct target of `Node::eval`, `Fiber::eval`, or a typed import. The eval entry
point resolves loaded BEAM modules only and does not consult DREAM's built-in
function table, so such a target raises `undef` (or runs OTP's `nif_error`
stub body when `erlang.beam` is on the code path).

Calls to those same functions from *inside* BEAM code work normally, which is
why the modules this example calls behave exactly as they would on standard
Erlang/OTP. To reach a built-in from Rust today, call a BEAM function that
wraps it.

## Next

- [Calling BEAM from Rust](../../docs/guides/calling-beam-from-rust.md) is the
  guide this example belongs to.
- [Calling Rust from BEAM](../../docs/guides/calling-rust-from-beam.md) covers
  the other direction.
- [Calling BEAM functions from Rust](../../docs/rust-interop/06-imports.md) is
  the complete API reference for imports, eval, and their error contracts.
