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
relationship SQLite has with an app. `cargo add`, and your `main()` hosts
a BEAM:

```rust
use dreamvm_native::embed::{Dream, DreamConfig};

fn main() -> anyhow::Result<()> {
    // A BEAM, inside your binary. No install, no release, no sidecar.
    let dream = Dream::start(DreamConfig::headless().code_path(otp_root()))?;
    let node = dream.node();

    // Your Rust service, under a real OTP supervisor. If it panics, the
    // supervisor restarts it. That is the whole reason to be here.
    node.spawn_gen_server::<PoolManager>("pool_manager", EtfTerm::Nil)?;

    // Compile a module and load it. At runtime. There is no file on disk,
    // no erlc, and no toolchain installed anywhere on the machine: DREAM
    // hosts the OTP compiler itself, so this is a function call.
    node.compile_and_load(CHECKOUT_SRC)?;

    // Call what you just compiled, from Rust, with types on the boundary:
    // args encoded, reply decoded, and a crash on the far side comes back
    // as an Err rather than as a dead process.
    let rows: Vec<Row> = node.eval_blocking("checkout", "run", &[10])?;

    println!("{} rows, via Erlang, via Rust, in one process", rows.len());

    dream.stop();
    Ok(())
}
```

`CHECKOUT_SRC` is just source. Keep it in a `.erl` file, a `const`, or
inline it in the Rust -- DREAM does not care, because nothing here goes
through the filesystem:

```erlang
-module(checkout).
-export([run/1]).

run(Count) ->
    %% And here is the trick: this Erlang is talking to a Rust process.
    %% It does not know that. It cannot know that.
    {ok, Conn} = gen_server:call(pool_manager, checkout),
    [conn:query(Conn, I) || I <- lists:seq(1, Count)].
```

Read that path again, because it is the shape of the whole project. Rust
hosts the VM. Rust compiles a module into it at runtime, with nothing on
disk. That module calls back into a supervised Rust process, and the
boundary is a `gen_server:call` in one direction and a typed
`eval_blocking` in the other. One OS process, one deploy, one place to look
when it breaks.

Elixir runs here too, and calls into Rust the same way -- `GenServer.call(:pool_manager, :checkout)`
from an evaluated Elixir expression reaches the same native server. Defining
an Elixir *module* at runtime additionally needs the `:elixir` application
started, which the embedded profile does not currently boot; the Erlang path
above has no such dependency. That seam is real and we would rather point at
it than paper over it.

Nothing about your existing Rust slows down, because none of it touches the
VM: you pay a memory floor and some binary size for the machinery you linked,
and the process-model costs apply only to the things you actually put on it.
So you can start by supervising one flaky worker, and grow from there at your
own pace.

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

Build the binary:

```sh
cargo build --release -p dreamvm-cli
alias dreamvm=./target/release/dreamvm
```

Write some Erlang:

```erlang
% factorial.erl
-module(factorial).
-export([fact/1]).

fact(0) -> 1;
fact(N) -> N * fact(N - 1).
```

Compile it and run it. DREAM is not just a runtime you feed bytecode to:
it carries the compiler, so it takes you from source to a running node
without a separate OTP install anywhere on the machine.

```sh
dreamvm erlc factorial.erl                 # -> factorial.beam
dreamvm run factorial.beam factorial:fact/1 20
# 2432902008176640000
```

Elixir works the same way, and the shell is the one you already know:

```sh
dreamvm elixirc lib/my_app.ex
dreamvm iex -S mix                         # or: dreamvm mix phx.server
```

Those are the real tools, not lookalikes -- `erlc`, `elixirc`, `iex`,
`mix`, `escript`, `dialyzer`, `ct_run` -- running against DREAM instead of
the C BEAM.

### Becoming the toolchain

You do not have to prefix anything, either. `dreamvm` is one binary that
dispatches on the name it is called by, so it can stand in for the OTP
toolchain wholesale:

```sh
dreamvm link ~/.local/bin     # erl, erlc, escript, ct_run, dialyzer,
                              # typer, elixir, elixirc, iex, mix -> dreamvm
export PATH=~/.local/bin:$PATH

mix test                      # your Makefiles, your CI, your rebar config,
make                          # your muscle memory. Nothing knows.
```

Now the existing build tooling in a project you did not write compiles and
runs on DREAM without being told. That is the pilot in one line: point
`PATH` at it, run what you already have, diff the behaviour and the
numbers against stock OTP, and change nothing else. Point `PATH` back to
undo it.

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
