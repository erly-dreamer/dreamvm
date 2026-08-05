# Erlang and Rust in one executable

**Why this matters.** You can add Rust services to an existing rebar3/Erlang
project and ship everything as a single binary. Your Erlang supervision trees
own the Rust service lifecycle, and callers use the standard `gen_server`
protocol.

This example is for Erlang developers adding a Rust service to a rebar3
project. The Erlang module starts a typed Rust counter, then calls it through
the ordinary `gen_server` protocol. Both sides use the same tagged tuples.

The project keeps the boundary in three places:

- `src/erlang_interop.erl` sends requests, matches replies, and reads an
  application resource from `priv`;
- `native/counter/src/lib.rs` implements the typed Rust service;
- `dream.build.toml` compiles the rebar3 application, links the Rust crate, and
  embeds the OTP runtime they need.

## Prerequisites

Assembly needs a distribution build of `dreamvm` on `PATH` and Rust. DREAM uses
the pinned rebar3 from its verified cache, imports a matching host executable,
or downloads the checked official release. rebar3's Erlang subprocesses run
through DREAM's compatibility commands, so a separate OTP installation is not
required.

From this directory:

```console
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --output build/bin/erlang-interop
./build/bin/erlang-interop erl -noshell -eval \
  'io:format("~p~n", [erlang_interop:run()]), halt(0).'
```

The program prints:

```text
{40,42}
```

The resulting file contains the compiled Erlang application, linked Rust
service, and selected OTP runtime. It can run from a directory containing only
that executable; it does not need the source tree, rebar3, loose application
files, or a system Erlang installation. `cargo xtask check-erlang-interop`
performs that clean-directory check and verifies the exact result.

## Edit and recompile the Erlang application

The assembled executable can also run rebar3 against the working tree. Give it
the path to a rebar3 archive, compile, and put rebar3's loose `ebin` directory
before the bundled application:

```console
REBAR3="$(mise which rebar3)"
./build/bin/erlang-interop escript "$REBAR3" compile
./build/bin/erlang-interop erl \
  -pa "$PWD/_build/default/lib/erlang_interop/ebin" \
  -noshell \
  -eval 'io:format("~p~n", [erlang_interop:development_snapshot()]), halt(0).'
```

The first run prints the source and resource carried by this checkout:

```text
{source_baseline,<<"resource-baseline\n">>}
```

Edit `src/erlang_interop.erl` or `priv/overlay-marker.txt`, then repeat the two
commands. rebar3 updates `_build`, and the `-pa` path makes those modules and
resources take precedence over the immutable copy in the executable. Remove
`-pa` to run the bundled release snapshot again.

This development command needs an external rebar3 archive. `mise which rebar3`
is one convenient source; another rebar3 installation can be passed by absolute
path. The archive itself runs through the assembled executable's `escript`, and
DREAM puts its own `erl`, `erlc`, and `escript` commands first for compiler
subprocesses. The checked workflow also runs with an otherwise empty `PATH`, so
it cannot borrow a system Erlang installation. Project plugins or hooks that
invoke unrelated programs such as Git or a native compiler still need those
programs on the development host.

## What to read next

- [Supervised counter](../supervised-counter/) for the Mix/Elixir equivalent
- [Gleam interop](../gleam-interop/) for the Gleam equivalent
