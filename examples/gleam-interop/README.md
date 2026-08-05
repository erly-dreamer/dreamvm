# Gleam and Rust in one executable

**Why this matters.** You can add Rust services to a Gleam application and have
them communicate through ordinary BEAM messages. The Rust service gets a pid
and participates in supervision just like a Gleam or Erlang process.

This example is for Gleam developers who want a Rust service behind an ordinary
BEAM protocol. Gleam starts a typed Rust counter with `dreamvm:spawn_native/3`,
then calls it twice with `gen_server:call/2`. Both halves use the same tagged
tuples, so there is no project-specific bridge layer.

The project keeps the boundary small:

- `src/gleam_interop.gleam` declares the message types, calls the service, and
  exposes a development marker;
- `src/gleam_interop_ffi.erl` reads one application resource from `priv`;
- `native/counter/src/lib.rs` implements those messages with the public
  `dreamvm-native` SDK;
- `dream.build.toml` compiles the Gleam project, links the Rust crate, and
  embeds the OTP runtime they need.

## Run it

You need a distribution build of `dreamvm` on `PATH` and Rust. DREAM uses the
pinned Gleam compiler from its verified cache, imports a matching host
executable, or downloads the checked official release. Gleam's Erlang compiler
subprocesses run through the distribution executable, so a separate Erlang
installation is not required. Building that distribution executable from the
DREAM checkout has its own toolchain requirements.

From this directory:

```console
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --output build/bin/gleam-interop
./build/bin/gleam-interop erl -noshell -eval \
  'io:format("~p~n", [gleam_interop:run()]), halt(0).'
```

The program prints:

```text
{40,42}
```

The generated executable contains the compiled Gleam application, linked Rust
service, and selected OTP runtime. Copying only that file to a clean directory
is enough to run this example; it does not need Gleam or a system Erlang
installation there. `manifest.toml` and `dream.build.lock` keep the Gleam and
Cargo inputs stable across later builds.

## Edit and recompile the Gleam application

Gleam is a native compiler, so it remains a development input. Give it a
directory of Erlang commands backed by the assembled executable, export the
current project, and put the loose application ahead of the bundled copy:

```console
GLEAM="$(mise which gleam)"
DREAM_TOOLS="$PWD/build/dream-tools"
mkdir -p "$DREAM_TOOLS"
./build/bin/gleam-interop link "$DREAM_TOOLS" --force

PATH="$DREAM_TOOLS" \
  XDG_CACHE_HOME="$PWD/build/gleam-cache" \
  "$GLEAM" export erlang-shipment
./build/bin/gleam-interop erl \
  -pa "$PWD/build/erlang-shipment/gleam_interop/ebin" \
  -noshell \
  -eval 'io:format("~p~n", [gleam_interop:development_snapshot()]), halt(0).'
```

The first run prints:

```text
{<<"source-baseline">>,<<"resource-baseline\n">>}
```

Edit the string in `development_snapshot` or `priv/overlay-marker.txt`, then
repeat the export and run commands. Gleam rebuilds `build/erlang-shipment`, and
`-pa` makes that application take precedence over the immutable copy in the
executable. Remove `-pa` to run the bundled release snapshot again.

The checked workflow gives Gleam an otherwise empty `PATH`, so its Erlang
compiler subprocesses cannot borrow host `erl`, `erlc`, or `escript`. The Gleam
executable itself is still external; `dreamvm link` does not create a `gleam`
command. `XDG_CACHE_HOME` chooses the package cache but does not fill it or
disable network access. A dependency-bearing project may still need registry
credentials and network access on its first build. If a project invokes Git, a
native compiler, or another program, add that program's directory after
`$DREAM_TOOLS` on `PATH` deliberately.

## What to read next

- [Supervised counter](../supervised-counter/) for the Elixir equivalent
- [Erlang interop](../erlang-interop/) for the Erlang/rebar3 equivalent
