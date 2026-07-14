# Supervised counter

This example is for Elixir developers adding a Rust service to an ordinary Mix
application. The application supervisor starts a typed Rust counter, and the
Elixir side calls it with `GenServer.call/2`. The test increments the counter,
crashes its Rust process, observes a new pid, checks that state reset to zero,
and calls the restarted service again.

The Rust and Elixir code live together:

- `native/counter/src/lib.rs` defines the typed request protocol and service;
- `lib/supervised_counter/application.ex` contains the normal OTP child spec;
- `lib/supervised_counter/demo.ex` drives the crash and restart;
- `dream.build.toml` compiles and embeds the Mix application beside the native
  crate;
- `test/supervised_counter_test.exs` copies only the assembled DREAM binary to
  a clean directory and runs the behavior there.

## Prerequisites

- an installed distribution build of `dreamvm` on `PATH`;
- the Rust, Erlang, and Elixir toolchains pinned by DREAM's `mise.toml`.

From this directory, assemble the application-specific VM and run the Mix test:

```console
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --eject build/assembled \
  --output build/bin/dreamvm
mise exec -- mix test --no-start
```

Expected result:

```text
Result: 1 passed
```

`--no-start` keeps the host OTP VM from starting this application. The ExUnit
case copies the generated executable to a clean directory and starts the
bundled application there. The Rust service is linked and registered in the
same executable; no loose `ebin`, application source, or system Elixir runtime
is available to the child. The panic report in its captured output is expected:
only the counter process dies, and its Elixir supervisor replaces it.

The native crate names only the public `dreamvm-native` package. While DREAM's
crates remain unpublished, `dreamvm build` resolves that exact package version
from the source bundle carried by the distribution CLI.
