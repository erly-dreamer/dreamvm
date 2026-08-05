# Adding Rust to an Erlang project

If you want stateful Rust in an Erlang system, the traditional options are a
NIF — which runs on the caller's process and takes it down when it panics — or
a port program, which is a separate OS process behind a byte pipe.

DREAM offers a third: write a Rust struct, register it, and start it as a
process. It gets a pid and speaks the `gen_server` protocol, so your existing
supervisors own its lifecycle and your existing calling code does not change.

The runnable version is the
[erlang-interop example](../../examples/erlang-interop/).

## Project layout

A standard rebar3 project, plus a `native/` directory and a build manifest:

```text
erlang-interop/
├── dream.build.toml          # assembly manifest
├── rebar.config              # ordinary rebar3 config
├── src/
│   └── erlang_interop.erl    # Erlang application code
└── native/
    └── counter/              # Rust crate
        ├── Cargo.toml
        └── src/lib.rs
```

`dream.build.toml` ties them together — it compiles the Erlang application via
rebar3, builds the Rust crate, and bundles both with the OTP runtime into one
executable. See [Application assembly](assembly.md).

## Calling Rust from Erlang

The Rust service is registered under an atom, started with
`dreamvm:spawn_native/3`, and called like any other `gen_server`:

```erlang
run() ->
    {ok, Counter} = dreamvm:spawn_native(erlang_counter, [], counter),

    %% Counter is a normal pid. The implementation happens to be Rust, but the
    %% caller uses the same request and reply tuples as any Erlang gen_server.
    {count, First} = gen_server:call(Counter, {increment, 40}),
    {count, Second} = gen_server:call(Counter, {increment, 2}),
    {First, Second}.
```

`spawn_native/3` takes the registered native type, its init arguments, and the
name to register the process under. It has the same start-link shape as any
other child, so it drops into a supervisor's child list without a wrapper.

The tuples are not a translation layer. The Rust side derives its codec so that
`Increment(i64)` *is* `{increment, N}` on the wire — see
[Messages and terms](messages-and-terms.md), and
[Call Rust from BEAM code](calling-rust-from-beam.md) for writing the Rust
half.

## Development workflow

Rebuilding the whole executable for a one-line Erlang change would be tedious,
so the assembled executable can compile and run your application in place.

Compile with rebar3 through the executable's `escript` command:

```console
./build/bin/erlang-interop escript /path/to/rebar3 compile
```

Then use `-pa` so the freshly compiled `ebin` takes precedence over the copy
bundled in the binary:

```console
./build/bin/erlang-interop erl -pa "$PWD/_build/default/lib/erlang_interop/ebin" \
  -noshell -eval '...'
```

You iterate on Erlang at rebar3 speed, while still running against the exact
native service and OTP runtime you will ship. That last part is the reason to
do it this way rather than testing against a system Erlang install — the
runtime under test stays the one you deploy.

## Building for deployment

```console
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --output build/bin/erlang-interop
```

The result contains the compiled Erlang application, the compiled Rust service,
and the OTP runtime. It runs on a target machine with no source tree, no system
Erlang, no rebar3, and no loose application files.

## Erlang or Elixir?

Both paths are equally supported; the difference is your ecosystem, not DREAM's
capability.

Choose Erlang when you have an existing rebar3 codebase, an Erlang-fluent team,
or a preference for Erlang's tooling. Choose [Elixir](elixir-with-rust.md) when
you are starting fresh and want Mix, Hex conventions, and the Elixir library
ecosystem — including Phoenix.

## What to read next

- [Call Rust from BEAM code](calling-rust-from-beam.md) — writing the Rust
  half.
- [Supervision](supervision.md) — restart policies from either side.
- [Application assembly](assembly.md) — the manifest that joins the two.
- [Erlang interop example](../../examples/erlang-interop/) — this guide as a
  checked project.
