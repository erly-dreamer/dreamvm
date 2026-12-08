# Run an existing Rustler NIF on DREAM

Keep your Rustler source and its Elixir or Erlang wrapper when you move a
native implemented function (NIF) to DREAM. Build the function into an
executable, then run the same calls on stock Erlang/OTP to check that callers
still see the same results, exceptions, and resource state.

## Build the Rust library into the application

With DREAM, OTP, Elixir, and Rust installed, start with the
[webhook example](../../../examples/07-rust-bifs-and-rustler-nifs/README.md).
Its Elixir application uses an existing Rustler library to remember which
webhook deliveries it has seen.

```sh
cd examples/07-rust-bifs-and-rustler-nifs
dreamvm build --output build/webhook_hmac
./build/webhook_hmac run
```

The walkthrough sends duplicate deliveries to a rolling window and reports
which ones were accepted. The window lives in Rust, and the executable
already contains the native code that updates it.

For your own native crate, keep the Rustler dependency and make both forms
of the library available by declaring the crate types in `Cargo.toml`.

```toml
[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
rustler = "0.37"
```

The `cdylib` is the shared library stock OTP opens. For the assembled
executable, DREAM selects its Rustler 0.37.4 source-compatibility shim
and statically links the `rlib`. Pin `rustler = "=0.37.4"` to compare with
that exact upstream release, as the example does. Check the
[Rustler compatibility report](../../reference/rustler-compatibility-report.md)
if the crate uses low-level APIs.

Point `[rust] manifest` in the application's `dreamvm.toml` at the native
crate or its Cargo workspace. The webhook app builds its Rustler crate and
its DREAM-native functions from a single Cargo workspace.

```toml
[project]
name = "webhook_hmac"
runtime = "elixir"
beam = { kind = "mix" }
entry = "Elixir.WebhookHmac.Walkthrough:run/0"

[rust]
manifest = "native/Cargo.toml"
companion_modules = ["webhook_fast_bif"]
```

## Keep the wrapper and its load hook

The Rustler crate names the BEAM module that owns its `#[rustler::nif]`
functions. An Elixir wrapper's module atom starts with `Elixir.`.

```rust
rustler::init!("Elixir.WebhookHmac.LegacyNif");
```

Keep the wrapper's `@on_load` hook and its direct call to
`:erlang.load_nif(path, 0)`. On stock OTP the path names the shared library
under the application's `priv/` directory. On DREAM the same call activates
the linked functions for this version of the wrapper module. Its function
names and arities (argument counts) must match the Rust exports.

An Erlang wrapper uses `-on_load(load_nif/0).` and calls
`erlang:load_nif(Path, 0)` in `load_nif/0`. Match its module atom literally,
for example `rustler::init!("webhook_nif");` for `-module(webhook_nif).`
Only the example's DREAM-native module, `webhook_fast_bif`, needs a generated
companion here. If the Rustler wrapper fails to load, look up its return
value in the [Rustler function reference](../../reference/rust-sdk/rustler-functions.md).

## Check resource identity with a repeat delivery

A Rustler resource lets the caller hold an opaque BEAM reference to a Rust
value. In the example, `#[rustler::resource_impl]` registers the
`RollingWindow` resource type and `window_new/1` returns a
`ResourceArc<RollingWindow>`. Record the same fingerprint twice in the
example's `dreamvm dev` shell.

```elixir
alias WebhookHmac.LegacyNif
window = LegacyNif.window_new(2)
true = LegacyNif.window_record(window, "delivery-a")
false = LegacyNif.window_record(window, "delivery-a")
1 = LegacyNif.window_size(window)
```

The second call sees the fingerprint the first one recorded. Passing
`window` to another process in the same VM shares that window too. The same
probe works in Erlang using the wrapper's full module atom.

```erlang
Nif = 'Elixir.WebhookHmac.LegacyNif',
Window = Nif:window_new(2),
true = Nif:window_record(Window, <<"delivery-a">>),
false = Nif:window_record(Window, <<"delivery-a">>),
1 = Nif:window_size(Window).
```

If your resource owns something that needs cleanup, keep its Rustler
lifecycle callbacks. The [resource reference](../../reference/rust-sdk/rustler-resources.md)
shows how to test the destructor and the `down` callback for a monitored PID.

## Carry over Serde and dirty scheduling

For a NIF that already uses Serde, enable the same feature in its native
crate. `SerdeTerm<T>` lets a Rust type describe how to read or write a BEAM
term. For instance, a function can take a list of strings with
`rustler::SerdeTerm<Vec<String>>`.

```toml
[dependencies]
rustler = { version = "=0.37.4", features = ["serde"] }
serde = { version = "1", features = ["derive"] }
```

Include the caller's exact term shape in your tests. A Serde sequence
encodes as a list, a Rust string encodes as a binary, and a named struct
carries a `__struct__` key. To match an Elixir struct named
`MyApp.Reading`, put `#[serde(rename = "Elixir.MyApp.Reading")]` on the Rust
type. The [Serde reference](../../reference/rust-sdk/rustler-serde.md)
covers atom names and fallible conversions.

Keep short NIFs on the normal scheduler. For a CPU-heavy batch or a blocking
I/O operation, preserve Rustler's `#[rustler::nif(schedule = "DirtyCpu")]`
or `#[rustler::nif(schedule = "DirtyIo")]` respectively. The caller waits
for the result while a worker runs the native function, leaving the normal
scheduler free to run other BEAM processes.

## Compare the same contract on stock OTP

In your existing Rustler application, build the shared library with the
usual stock OTP toolchain. Put the repeat-delivery assertions in an ExUnit
test and run that same file on both runtimes. For a file named
`test/window_test.exs`, run these from the Mix root with stock `mix` on
your path so the first run loads the upstream Rustler library.

```sh
mix test test/window_test.exs
dreamvm mix test test/window_test.exs
```

Compare what the caller can observe. For the webhook library, malformed
`content-length` input makes the Rust code panic. Both runs should catch
`:nif_panicked` and then accept a valid header on the next call. For a
dirty function, compare its reply or exception. For resource cleanup, observe
the callback or its message. Each VM creates its own PIDs and references.

To compare a **statically linked executable** with stock OTP, use the
[shared-source Rustler oracle](../../../acceptance/rustler_oracle/README.md).
With the checkout's toolchain installed, build the executable from the DREAM
repository root and pass its path to the comparison.

```sh
dreamvm build --manifest acceptance/rustler_oracle/dreamvm.toml --output build/rustler_oracle
cargo xtask check-rustler-oracle --dream-executable ./build/rustler_oracle
```

The second command builds the stock OTP library from the same source and
compares both runs, including their dirty calls, Serde conversions, and
resource lifecycle messages.

## Choose the boundary for the next function

Stay on Rustler when you ship the same library to stock OTP users or need
to preserve a wrapper and its resources. For a new function used only on
DREAM, a typed `#[bif]` lets Rust's argument and return types define the
call directly. The webhook app uses both choices in one request. It keeps
the rolling window on Rustler and calls a typed BIF to verify the signature.
Follow [Call Rust and supervise it from Elixir](04-elixir-with-rust.md) to
add a typed function beside your existing NIF.
