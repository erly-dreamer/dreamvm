# Troubleshoot your first run

Match a failing test, BEAM call, or CLI command to its symptom below. Each
fix gives you a way to check the runtime, the value, or the project setting
involved before you change application code.

| BEAM & CLI | Rust host SDK |
| --- | --- |
| [Unknown config key or missing manifest](#the-cli-reports-an-unknown-key-or-a-missing-rust-manifest) | [Blocking call panics](#a-_blocking-call-panics-in-tokiotest) |
| [Missing OTP (Erlang's runtime and standard libraries) or Elixir](#the-build-or-test-cant-find-otp-or-elixir) | [BEAM execution unavailable](#a-beam-call-returns-evalerrorunavailable) |
| [Function not found](#a-beam-call-returns-evalerrorundef) | [Text reply fails to decode](#a-text-reply-fails-to-decode-as-rust-string) |
| | [Reloaded code can't access a host extension](#reloaded-rust-code-returns-extensionerrorunsupportedindevreload) |

## A `*_blocking` call panics in `#[tokio::test]`

Tokio's default test runtime uses one thread. Use the async SDK methods in
the test so Tokio can run other tasks while the VM starts and stops.

```rust,test_harness
use dreamvm::prelude::*;

#[tokio::test]
async fn vm_drains() -> Result<(), Box<dyn std::error::Error>> {
    let vm = Vm::start(VmConfig::new()).await?;
    assert_eq!(vm.stop().await?, ShutdownOutcome::Drained);
    Ok(())
}
```

If the test specifically exercises a blocking API, use an ordinary
`#[test]`, or use `#[tokio::test(flavor = "multi_thread")]` with Tokio's
`rt-multi-thread` feature. In a DREAM scheduler callback, such as a
synchronous `TypedGenServer` handler or a `#[bif]` function, use the API
for that process context.

## A BEAM call returns `EvalError::Unavailable`

Read the diagnostic to distinguish a build setting from a boot setting.

| Diagnostic mentions | Cause and fix |
| --- | --- |
| Enable the `beam-core` Cargo feature | The binary has no bytecode interpreter. Add `"beam-core"` alongside `"actors"` in the `dreamvm` dependency's features, then rebuild. |
| Unavailable in this VM | The binary has an interpreter, but this VM booted with BEAM execution disabled. Remove `.native_only()` from `VmConfig::new()`, supply your code path or runtime bundle, and start a new VM. For a project configuration, check whether `[project] runtime = "none"` selected native-only operation. |

## A BEAM call returns `EvalError::Undef`

The VM couldn't find an exported function under the requested module, name,
and argument count (its *arity*). Read all three parts in the error and confirm
the function is public and exported with that arity. For example, Elixir's
one-argument `Parcel.quote/1` uses the module string `"Elixir.Parcel"`, while
Erlang's `parcel:quote/1` uses `"parcel"`.

If the name and arity are correct, check that this VM can find the compiled
module. In a host built with `beam-core`, load your module's bytes before
calling it. This helper returns the module name the loader actually read.

```rust
use dreamvm::prelude::*;

async fn load(node: &Node, bytes: &[u8]) -> Result<Atom, EvalError> {
    node.load_beam_bytes(bytes).await
}
```

On an ordinary host thread, use `node.load_beam_bytes_blocking(bytes)?`.
For a whole application, configure its library directories or runtime bundle
as described in [Embedding DREAM](../../reference/rust-sdk/embedding.md).

## A text reply fails to decode as Rust `String`

The same two letters can reach Rust as a list of integers or as a binary
(a byte buffer). Rust's `String` decoder expects a binary containing UTF-8.
Check the returned value's shape in either shell, `dreamvm erl` or
`dreamvm iex`.

```erlang
is_list("hi").          % true: list of code points
is_binary(<<"hi">>).    % true: binary
```

```elixir
is_list(~c"hi")        # true: list of code points
is_binary("hi")        # true: binary
```

Both list forms contain the integers 104 and 105. Return the binary form
for a Rust `String`. For a charlist (a list of Unicode code points), decode
as `Vec<u32>`, a growable vector of unsigned 32-bit integers. In a call
such as `node.eval::<Vec<u32>>(...)`, Rust's `::<T>` syntax tells DREAM
which type to decode.

## The CLI reports an unknown key or a missing Rust manifest

`dreamvm.toml` describes how to run or assemble the project. Rust crate
dependencies and their features go in Cargo's own `Cargo.toml`. Check the
reported key against the [configuration tables](../../reference/configuration.md),
including which table owns it.

If the error says the configured `[rust] manifest` is missing, set it to the
actual Cargo file relative to `dreamvm.toml`. For a Rust binary with both
files side by side, use this minimal `dreamvm.toml`.

```toml
[project]
name = "parcel_counter"
runtime = "none"

[rust]
manifest = "Cargo.toml"
```

In a mixed starter, the Rust library lives at `native/service/Cargo.toml`.
Run `dreamvm config check` from the project directory after editing, then
retry the original command.

## Reloaded Rust code returns `ExtensionError::UnsupportedInDevReload`

If `try_extension::<T>()` returns `ExtensionError::UnsupportedInDevReload`,
a reloaded function tried to borrow a host value such as a connection pool.
A borrow is a temporary reference to a value without copying it. A rebuilt
Rust type can have a different memory layout, so the host can't share that
value with the reloaded function.

Link the crate that uses the extension into the host executable, rebuild,
and run that executable to exercise the lookup. If the rest of the code
needs live reload, keep the extension access in the host and pass the result
across the boundary as a message. The [reload guide](../polyglot/06-dev-reload-lints-and-specs.md)
covers the service state you can carry across an edit.

## The build or test can't find OTP or Elixir

In a DREAM source checkout, run the following to install the pinned tools
and confirm which installations `mise` selected.

```sh
mise install
mise current
mise exec -- erl -noshell -eval 'io:format("~ts~n", [code:root_dir()]), halt().'
mise exec -- elixir --version
```

If the failing command uses a different shell, run it under `mise exec --`
too. For an explicit installation, set `DREAMVM_OTP_ROOT` to the root
printed by Erlang (it contains `lib/kernel-*/ebin`) and, for Elixir, set
`DREAMVM_ELIXIR_ROOT` to the directory containing `lib/elixir/ebin`. Fix
or unset a stale override before retrying. For a pure-Rust worker, use the
[actors-only installation](01-install.md#choose-features-for-a-rust-application).
