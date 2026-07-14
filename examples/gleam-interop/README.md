# Gleam and Rust in one executable

This example is for Gleam developers who want a Rust service behind an
ordinary BEAM protocol. Gleam starts a typed Rust counter with
`dreamvm:spawn_native/3`, then calls it twice with `gen_server:call/2`. Both
halves use the same tagged tuples, so there is no project-specific bridge
layer.

The project keeps the boundary small:

- `src/gleam_interop.gleam` declares the message types and calls the service;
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
