# Erlang and Rust in one executable

This example is for Erlang developers adding a Rust service to a rebar3
project. The Erlang module starts a typed Rust counter, then calls it through
the ordinary `gen_server` protocol. Both sides use the same tagged tuples.

The project keeps the boundary in three places:

- `src/erlang_interop.erl` sends requests and matches replies;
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
