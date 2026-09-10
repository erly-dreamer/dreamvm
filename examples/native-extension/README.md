# Write a BEAM-callable Rust extension

**Why this matters.** You can write short Rust functions that Erlang and Elixir
code can call directly—like native library functions but running inside DREAM
instead of through a NIF. Unlike traditional NIFs, these functions run with
full crash isolation and can access application configuration at runtime.

This example exposes three short Rust functions as the BEAM module
`native_extension`. This example targets the default owning-term composition.
BEAM code creates an opaque counter resource, passes it
between calls, and observes the same Rust state each time. The amount added by
each call is multiplied by `increment_scale` from the application's live OTP
environment. The Erlang caller changes that setting between calls so the
example also proves that the generated reader does not cache it.

The Rust crate has one dependency: `dreamvm-native`. Its three authoring tools
fit together like this:

- `#[bif]` registers a module, function, and arity that BEAM code can call.
- `#[resource]` gives a Rust type an opaque, reference-counted BEAM handle.
- `#[app_env]` generates typed readers for the live application environment in
  the default composition. The selected term kernel does not expose this
  accessor until its resident ETS lookup and decode can run as a bounded
  continuation.

The BIF signatures name `u64` and `Resource<Counter>` directly. DREAM applies
the same term codec used by messages and imports, so the body does not unpack
raw terms or type-erased resource handles.

Read [`native/extension/src/lib.rs`](native/extension/src/lib.rs) first. The
small Erlang caller in
[`src/native_extension_demo.erl`](src/native_extension_demo.erl) shows the
terms seen on the other side.

The [native functions guide](../../docs/guides/native-functions.md) walks
through `#[bif]`, resources, and application configuration in order.
[Rustler or DREAM-native?](../../docs/guides/rustler-vs-native.md) places this
path beside the Rustler compatibility path and explains reductions, ownership,
and scheduling choices.

## Run it

Assembly needs a distribution build of `dreamvm` on `PATH` and Rust. DREAM
acquires its pinned rebar3 release when the verified cache and build host do
not already provide it.

From this directory:

```console
dreamvm build \
  --locked \
  --output build/bin/native-extension
./build/bin/native-extension erl -noshell -eval '
  {ok, _} = application:ensure_all_started(native_extension_demo),
  Result = native_extension_demo:run(),
  io:format("~p~n", [Result]),
  halt(0).'
```

The program prints:

```text
{3,7,7}
```

`add/2` requests an `EnvOps` context because application environment reads are
VM effects. It is still a synchronous BIF: keep this work short and do not
wait, perform blocking I/O, or hold a resource lock while calling back into the
VM. Resources are local handles and cannot be sent through Erlang distribution.

Repository checks assemble the example, copy only its executable to a clean
directory, and verify the result:

```console
cargo xtask check-native-extension
```

## What to read next

- [Ported NIF](../ported-nif/) if you're migrating an existing Rustler NIF
- [Native counter](../native-counter/) for full typed services instead of
  individual functions
