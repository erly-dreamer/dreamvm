# DREAM

**D**aniel's **R**usty **E**rlang **A**bstract **M**achine.

A ground-up Rust implementation of the BEAM. It loads your existing
`.beam` files, speaks Erlang distribution, and joins a BEAM cluster as
an ordinary node. It is not a port of the C BEAM, and not a new language:
it is a different engine under the same hood.

The thing that makes it interesting is what else it runs.

## The pitch, briefly

Most serious backends are secretly two systems. There is a coordination
layer -- connections, routing, supervision, clustering, the part that has
to stay up and degrade gracefully -- and the Erlang runtime has been the
best answer to that for decades. And there is a computation layer --
parsing, crypto, media, storage engines -- where a systems language wins
by a margin nobody argues about.

The usual move is to pick a runtime for one layer and bolt the other on:
a NIF that can take down the node, a sidecar with its own deploy and its
own dashboard, a port that serializes everything twice. None of these are
wrong. They are just taxes, and once you start paying them you never stop.

DREAM is one VM where both layers are native. Rust code runs *inside* it
as real processes: supervised, linked, monitored, with pids, sitting in
the same tree as your GenServers. When Elixir calls one, it writes a plain
`GenServer.call` and genuinely cannot tell what language answered.

`docs/why-dream.md` is the long version, including the measured cost of
the boundary and an honest list of when you should not use this.

## What that looks like

**Your existing release, on a different engine.** DREAM ships drop-in
shims for the tools you already run, so a pilot is mostly boring:

```sh
dreamvm daemon --name n1@127.0.0.1 --cookie mycluster   # a real BEAM node
dreamvm mix phx.server                                  # your Phoenix app
dreamvm iex -S mix                                      # the shell you know
dreamvm erlc lib/thing.erl                              # erlc, escript, dialyzer, ct_run, ...
```

Nothing about your Elixir becomes DREAM-specific. It stays ordinary BEAM
code, which is what keeps the road back to stock OTP open.

**A Rust process your supervision tree owns.** Here is a service written
in Rust (trimmed), answering a typed protocol:

```rust
impl TypedGenServer for PoolManager {
    type State = Pool;
    type Call  = PoolRequest;   // decoded from the inbound $gen_call
    type Cast  = PoolCast;
    type Info  = PoolInfo;

    fn init(args: EtfTerm) -> Result<Self::State, EtfTerm> {
        Ok(Pool::with_size(decode_size(&args)?))
    }

    fn handle_call(state: Self::State, req: Self::Call) -> TypedCallReply<..> {
        match req {
            PoolRequest::Checkout => /* ... */,
            PoolRequest::Stats    => /* ... */,
        }
    }

    // handle_cast, handle_info -- and handle_foreign, which is REQUIRED:
    // a message that decodes as none of your protocol is a case you have
    // to answer for, not one you get to forget about.
}

register_native_typed_gen_server!(pool_manager, PoolManager);
```

Supervise it from Elixir as an ordinary child:

```elixir
children = [
  MyAppWeb.Endpoint,
  %{id: :pool_manager,
    start: {:dreamvm, :spawn_native, [:pool_manager, [size: 8], :pool_manager]}}
]

Supervisor.init(children, strategy: :one_for_one)
```

and call it from anywhere, including a LiveView:

```elixir
{:ok, stats} = GenServer.call(:pool_manager, :stats)
```

That last line is the whole point: it is a plain `GenServer.call`, and the
caller has no idea. If the Rust process panics it becomes an ordinary
process crash, the supervisor restarts it, and the node shrugs. The crash
report is the format your tooling already parses. This is what a NIF has
never been able to give you -- the fast path can fail without taking the
machine down with it.

**Or the other direction: DREAM inside a Rust binary.** If you are a Rust
shop that has started hand-rolling a supervisor out of tokio tasks and
channels, you can link the real thing in as a crate, roughly the
relationship SQLite has with an app:

```rust
use dreamvm_native::embed::{Dream, DreamConfig};

let dream = Dream::start(DreamConfig::headless())?;

// main() now hosts a supervision tree, restart strategies included, and
// can join a cluster. Your existing code paths never touch the VM, so
// none of them slow down: you pay a memory floor and some binary size.

dream.stop();
```

You can start by supervising one flaky worker and grow from there.

## Status

DREAM runs Phoenix LiveView across a multi-node cluster with PubSub and
Presence over mTLS distribution, hot code reload, and the BEAM strengths
intact. Behaviour is checked continuously against real OTP: where DREAM
disagrees with the C BEAM on a `.beam` input, that is a bug, and the
differential test suite exists to catch it.

The current work is the Rust interop layer described above -- the process
tiers, the supervision seams, and the ergonomics around them. It is
landing now, and it moves. Treat the Rust-side API as unstable.

**DREAM is pre-1.0.** OTP has twenty-five years of production scar tissue;
DREAM has a serious differential test suite against it and a young
codebase. The compatibility posture caps your downside -- your `.beam`
files never stop being ordinary BEAM code, so the road back to stock OTP
stays open -- but a conservative organisation should treat this as an
engine swap to pilot carefully, not a default to reach for.
`docs/known-limitations.md` is kept honest on purpose, and it is the right
thing to read before evaluating DREAM for anything that matters.

The pinned reference toolchain is OTP 29.0.1, Elixir 1.20, Gleam 1.15.

## Try it

```sh
cargo build --release -p dreamvm-cli

./target/release/dreamvm run \
    crates/dreamvm-test-fixtures/fixtures/factorial.beam \
    factorial:fact/1 20
# 2432902008176640000
```

`docs/install.md` covers the real install paths: cargo, the mise plugin,
and the compat binary.

## Documentation

`docs/README.md` is the full index. The ones worth knowing about:

- `docs/why-dream.md` -- the case for DREAM, the measured cost of the
  boundary, and when *not* to use it.
- `docs/known-limitations.md` -- what does not work yet. Read this one.
- `docs/beam-compat-matrix.md` -- per-module coverage.
- `docs/rust-interop/` -- the Rust process tiers and the interop design.
- `docs/deploy-guide.md` -- systemd and Kubernetes.
- `docs/diagnostic-runbook.md` -- when it misbehaves.

## Working on DREAM

`CLAUDE.md` is the entry point for contributors and agents: project
posture, the disciplines that are not negotiable (BEAM compatibility, real
`.beam` fixtures, differential testing against pinned OTP), and the common
ways people get it wrong. From there, `docs/process/bootstrap.md` orients
you and `docs/design/01-architecture.md` maps the crates.

```sh
mise install     # one-time: the pinned BEAM toolchain
just gate        # fmt + clippy + layer rules; run before every commit
just preflight   # the full local CI sweep
```

erly is consumed as a path dependency at `../erly/`; that checkout needs to
be present before building.

## License

Apache-2.0.
