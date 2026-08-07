# Why DREAM

DREAM (Daniel's Rusty Erlang Abstract Machine) is a BEAM virtual machine
written in Rust. It runs Erlang and Elixir applications, and lets Rust services
join them as first-class BEAM processes. It can also run standalone, giving
pure Rust applications the BEAM process model without Erlang being involved at
all.

## The idea DREAM is built on

If you have not worked in the Erlang or Elixir ecosystem, the BEAM's reputation
rests on one design decision: every unit of work runs in an isolated,
lightweight process with its own mailbox, and processes communicate only by
sending messages. Nothing is shared, so nothing can be corrupted by a
neighbour.

The consequence is what makes it interesting. When a process fails, it fails
alone. A supervisor — another process whose only job is watching it — notices
and starts a replacement with clean state. Recovery is a property of the
system's structure rather than something each piece of code has to implement,
which is why BEAM systems tend to survive failures nobody anticipated.

DREAM's goal is to make that model available to Rust, and to let Rust and BEAM
code live in one runtime rather than on opposite sides of a boundary.

## The problem with mixing Rust and BEAM

To use Rust from an Elixir or Erlang application today, you pick a compromise:

1. **NIFs** run inside the caller's process. They are as fast as a function
   call, but a panic can take down the entire VM, and code that blocks without
   yielding stalls the schedulers.
2. **Ports** run an external program over standard I/O. You get OS-level
   isolation and lose process identity and BEAM semantics.
3. **Sidecars** run as separate network services. Strong isolation, at the cost
   of network latency, serialization, and a second deployment.

What all three share is that the Rust ends up *outside* the process model. It
cannot be supervised, linked, monitored, or addressed by pid, because from the
BEAM's point of view it is not a process.

DREAM puts it inside.

## What that gets you

A Rust service running in DREAM has a pid, a mailbox, links and monitors, a
supervisor, and access to distribution — the same mechanisms BEAM processes
use, not analogues of them.

So `GenServer.call(pid, request)` behaves the same whether that pid names an
Elixir process or a Rust service, and an Elixir supervisor restarts a crashed
Rust service exactly as it restarts a crashed Elixir one.

|                      | NIF       | Port      | Sidecar   | DREAM    |
|----------------------|-----------|-----------|-----------|----------|
| Has a pid            | No (host) | No        | No        | Yes      |
| Own mailbox          | No        | Binary    | No        | Yes      |
| Links and monitors   | No        | Exit only | No        | Yes      |
| Supervisor restarts  | No        | Yes       | External  | Yes      |
| Crash isolation      | None      | OS proc   | Network   | Process  |
| Call overhead        | ~0        | Pipe      | Network   | Message  |
| Distribution         | No        | No        | Manual    | Built-in |

### If you know Tokio

Think of DREAM as giving every task three things Tokio deliberately leaves out:
a stable identity (a pid), a dedicated queue (a mailbox), and a declared policy
for what happens when it fails (a supervisor).

The deeper difference is isolation. Tokio tasks share memory and an address
space, so a panic in one can leave shared state inconsistent for the rest.
DREAM processes share nothing, which is what makes restarting one a complete
repair rather than a hope.

DREAM does not replace Tokio. Async process homes run Rust futures on Tokio and
add process identity and lifecycle contracts around them.

## Two ways to use it from Rust

The default `dreamvm-native` feature set includes the full runtime. A Rust
application can embed one or more local VMs, call Erlang and Elixir libraries
through typed imports or `Node::eval`, and host Rust services alongside them.

A Rust-only application can select the smaller `native-processes` capability.
It gives you the process model and all three native process homes (async,
thread, and fiber) as a pure Rust dependency, with no BEAM engine:

```toml
[dependencies]
dreamvm-native = {
  path = "../dreamvm/crates/dreamvm-native",
  default-features = false,
  features = ["native-processes"]
}
```

That is the option for a Rust service that wants supervision, failure
propagation, and addressable stateful workers, and has no interest in Erlang.

DREAM's crates are not published to crates.io yet, so the path above points
into a source checkout. See [Installing DREAM](../guides/install.md).

## When DREAM is a good fit

Worth evaluating when at least one of these is true:

- an Erlang or Elixir application needs a substantial Rust component without a
  separate sidecar protocol;
- a Rust service benefits from pids, mailboxes, links, monitors, registered
  names, or supervision;
- both languages should exchange the same request and reply terms;
- an Elixir or Erlang supervisor should own a Rust service's lifecycle;
- the application should ship its runtime, BEAM applications, native crates,
  and resources as one executable; or
- OTP compatibility can be tested against your existing code during a gradual
  evaluation.

For a mixed application, a useful division: keep frequently changed
coordination and product logic in Erlang or Elixir, where hot code loading and
scheduler-enforced fairness pay off, and put bounded computation, blocking
libraries, and Rust-native state in the process home that suits it. Draw the
boundary along ownership and failure behaviour rather than assuming one
language is simply faster.

## When another design is simpler

DREAM is probably not the right choice when:

- stock OTP already serves the system and there is no native integration
  problem;
- a Rust application only needs ordinary async tasks and channels;
- OS-process or hostile-tenant isolation is required between components;
- the application depends on arbitrary third-party C NIF binaries;
- hard real-time scheduling is required;
- the important boundary is Python, a GPU runtime, or another system DREAM does
  not integrate; or
- pre-1.0 runtime and API risk is unacceptable.

DREAM is a young VM. It is pre-1.0 and tested differentially against the OTP
release pinned in `mise.toml` (currently 29.0.5), and real gaps remain. Plan an
evaluation around representative code, exercise deployment and operations, and
keep a path back to stock OTP. Because DREAM runs the same compiled bytecode,
comparing behaviour directly is straightforward — though DREAM-specific native
services would need an alternative implementation on the way back.

See [Known limitations](../reference/known-limitations.md) for the current gaps, and
[What works end-to-end today](../reference/what-works.md) for what is proven and by which
test.

## Current deployment boundaries

`dreamvm build` assembles a self-contained executable holding a minimal OTP or
Elixir runtime, ordered application graphs, native Rust crates, and `priv`
resources. Mix, rebar3, and Gleam produce application artifacts at build time;
the resulting executable does not need those tools to run.

Local embedded `Vm` instances have independent VM state and lifecycle but share
an OS process, allocator, and native code. A Rust application can give one VM a
distribution identity with `VmConfig::named_node`, or use `LocalCluster` to
start a fixed, startup-verified mesh of independent VMs. Dynamic membership,
seed discovery, and production reconnect policy remain application-level work.

## Try the relevant path

A Rust-only process model:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

Erlang calling a typed Rust service in a live test:

```console
cargo test --manifest-path examples/interop-testing/Cargo.toml
```

An Elixir supervisor owning a Rust service:

```console
cd examples/supervised-counter

dreamvm build \
  --locked \
  --eject build/assembled \
  --output build/bin/dreamvm

mise exec -- mix test --no-start
```

The [project README](../README.md) has the smallest example. The
[guides](../guides/README.md) are the learning path from there — first service,
cross-language calls, testing, assembly, and deployment.
