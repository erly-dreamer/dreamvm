# Run an existing Rustler NIF on DREAM

Keep your Rustler source and its Elixir or Erlang wrapper when you move a
native implemented function (NIF) to DREAM. Build the function into an
executable, then run the same calls on stock OTP (Erlang's runtime and
standard libraries) to check the results, exceptions, and resource state.

## Build the Rust library into the application

From a clone of the DREAM repository, build and run the
[webhook example](../../../examples/07-rust-bifs-and-rustler-nifs/README.md)
with DREAM, OTP, Elixir, and Rust installed. The Elixir application uses an
existing Rustler library to remember which deliveries it has seen.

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
and links the `rlib` (a static Rust library) into the executable. Pin
`rustler = "=0.37.4"` to compare with that exact upstream release, as the
example does. Check the
[Rustler compatibility report](../../reference/rustler-compatibility-report.md)
if the crate uses low-level APIs.

Point `[rust] manifest` in the application's `dreamvm.toml` at the native
crate or its Cargo workspace (a group of Rust packages built together,
like a Mix umbrella). The webhook app uses Mix, Elixir's build tool, and
builds its Rustler crate and DREAM-native functions from the same workspace.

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

For a rebar3 project, set `runtime = "otp"` and `beam = { kind = "rebar3" }`
under `[project]` and use your Erlang entry point, such as `webhook:run/0`.
The notation `Module:function/arity` gives the module, exported function,
and number of arguments.

## Keep the wrapper and its load hook

Choose the pair for your wrapper language. The name in `rustler::init!`
must match the wrapper's module atom (its symbolic name), and the wrapper
must export a stub for every NIF with the same argument count. On stock OTP,
put the shared library in `priv/`, the application's directory for native
libraries and assets. On DREAM the same load hook activates the linked
functions for this version of the module.

**Elixir.** The module atom includes the `Elixir.` prefix.

```rust
# extern crate dreamvm_rustler_shim as rustler;
rustler::init!("Elixir.WebhookHmac.LegacyNif");
# fn main() {}
```

```elixir
defmodule WebhookHmac.LegacyNif do
  @on_load :load_nif
  def load_nif do
    path = Application.app_dir(:webhook_hmac, "priv/liblegacy_rustler")
    :erlang.load_nif(String.to_charlist(path), 0)
  end

  def normalize_headers(_headers), do: :erlang.nif_error(:nif_not_loaded)
  def window_new(_capacity), do: :erlang.nif_error(:nif_not_loaded)
  def window_record(_window, _fingerprint), do: :erlang.nif_error(:nif_not_loaded)
  def window_size(_window), do: :erlang.nif_error(:nif_not_loaded)
end
```

**Erlang.** For a wrapper named `webhook_nif` in the same OTP application,
use its literal module name in Rust.

```rust
# extern crate dreamvm_rustler_shim as rustler;
rustler::init!("webhook_nif");
# fn main() {}
```

```erlang
-module(webhook_nif).
-on_load(load_nif/0).
-export([normalize_headers/1, window_new/1, window_record/2, window_size/1]).

load_nif() ->
    Path = filename:join(code:priv_dir(webhook_hmac), "liblegacy_rustler"),
    erlang:load_nif(Path, 0).

normalize_headers(_Headers) -> erlang:nif_error(nif_not_loaded).
window_new(_Capacity) -> erlang:nif_error(nif_not_loaded).
window_record(_Window, _Fingerprint) -> erlang:nif_error(nif_not_loaded).
window_size(_Window) -> erlang:nif_error(nif_not_loaded).
```

Only the example's DREAM-native module, `webhook_fast_bif`, needs a generated
companion. If the Rustler wrapper fails to load, look up its return
value in the [Rustler function reference](../../reference/rust-sdk/rustler-functions.md).

## Check resource identity with a repeat delivery

A Rustler resource lets the caller hold an opaque BEAM reference to a Rust
value. In the example, `#[rustler::resource_impl]` registers the
`RollingWindow` resource type and `window_new/1` returns a
`ResourceArc<RollingWindow>`. A `ResourceArc<T>` is a reference-counted
handle to a Rust value of type `T`. Record the same fingerprint twice in
the example's `dreamvm dev` shell.

```elixir
alias WebhookHmac.LegacyNif
window = LegacyNif.window_new(2)
true = LegacyNif.window_record(window, "delivery-a")
false = LegacyNif.window_record(window, "delivery-a")
1 = LegacyNif.window_size(window)
```

The second call sees the fingerprint the first one recorded. Passing
`window` to another process in the same VM shares that window too. The same
probe works in Erlang using the example's full module atom. If you chose
the Erlang wrapper above, bind `Nif = webhook_nif` instead.

```erlang
Nif = 'Elixir.WebhookHmac.LegacyNif',
Window = Nif:window_new(2),
true = Nif:window_record(Window, <<"delivery-a">>),
false = Nif:window_record(Window, <<"delivery-a">>),
1 = Nif:window_size(Window).
```

If your resource owns something that needs cleanup, keep its Rustler
lifecycle callbacks. The [resource reference](../../reference/rust-sdk/rustler-resources.md)
shows how to test the destructor and the `down` callback for a monitored
PID (process ID).

## Carry over Serde and dirty scheduling

For a NIF that already uses Serde, enable it in the native crate's Cargo
features (optional compile-time flags). `SerdeTerm<T>` lets a Rust type
describe how to read or write a term (any BEAM value). For example,
`rustler::SerdeTerm<Vec<String>>` reads a BEAM list into a growable Rust
vector of strings.

```toml
[dependencies]
rustler = { version = "=0.37.4", features = ["serde"] }
serde = { version = "1", features = ["derive"] }
```

Include the caller's exact term shape in your tests. A Serde sequence
encodes as a list, a Rust string encodes as a binary (byte buffer), and a
named struct carries a `__struct__` key. To match an Elixir struct named
`MyApp.Reading`, put `#[serde(rename = "Elixir.MyApp.Reading")]` on the Rust
type. The [Serde reference](../../reference/rust-sdk/rustler-serde.md)
covers atom names and fallible conversions.

Keep short NIFs on the normal scheduler. For a CPU-heavy batch or a blocking
I/O operation, preserve Rustler's `#[rustler::nif(schedule = "DirtyCpu")]`
or `#[rustler::nif(schedule = "DirtyIo")]` respectively. The caller waits
for the result while a worker runs the native function, leaving the normal
scheduler free to run other BEAM processes.

## Compare the same contract on stock OTP

Build your own NIF as a shared library for stock OTP and install it where
your wrapper looks in `priv/`. Put the repeat-delivery assertions in your
application's test suite and run them from its root on each runtime.

For Elixir, put the assertions in `test/window_test.exs` using ExUnit
(Elixir's test framework). Use stock `mix` for the first run.

```sh
mix test test/window_test.exs
dreamvm mix test test/window_test.exs
```

For Erlang, put the same assertions in an EUnit test such as
`test/webhook_nif_tests.erl`. Use stock OTP on your path for the first
run. The second command reads the rebar3 setting in `dreamvm.toml`,
prepares the native crate, and runs EUnit with DREAM's Erlang launchers.

```sh
rebar3 eunit
dreamvm test --beam
```

Check what happens after a failure, too. In the webhook library a malformed
`content-length` makes Rust panic. Put these assertions in your ExUnit test
or, for the Erlang wrapper, in an EUnit test with `eunit.hrl` included.

```elixir
alias WebhookHmac.LegacyNif
assert catch_error(LegacyNif.normalize_headers([{"content-length", "abc"}])) == :nif_panicked
assert %{"content-length" => "2"} == LegacyNif.normalize_headers([{"content-length", "2"}])
```

```erlang
Bad = [{<<"content-length">>, <<"abc">>}],
Good = [{<<"content-length">>, <<"2">>}],
?assertError(nif_panicked, webhook_nif:normalize_headers(Bad)),
?assertEqual(#{<<"content-length">> => <<"2">>}, webhook_nif:normalize_headers(Good)).
```

The valid header exercises the same NIF after the caller caught the panic.
For a dirty function, compare the reply or exception. For cleanup, compare
the callback's message, matching the PID or reference created within that
run.

## Choose the boundary for the next function

Stay on Rustler when you ship the same library to stock OTP users or need
to preserve a wrapper and its resources. For a new function used only on
DREAM, `#[bif]` exports a built-in function (BIF) whose Rust argument
and return types define the call directly. The webhook app uses both in
one request. It keeps the rolling window on Rustler and calls a typed BIF
to verify the signature.
Follow [Call Rust and supervise it from Elixir](04-elixir-with-rust.md) to
add a typed function beside your existing NIF.
