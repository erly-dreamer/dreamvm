# Why DREAM

DREAM is for applications that want BEAM process semantics and native Rust
code in one runtime. It loads ordinary `.beam` files and lets Rust services use
the same pids, mailboxes, links, monitors, registered names, and supervision
relationships as Erlang and Elixir processes.

That combination is useful when the boundary between Rust and BEAM is itself
causing friction. It is not a reason to replace a system that already has the
right runtime and a boundary that works.

## The boundary DREAM provides

A BEAM application commonly reaches native code in one of three ways:

| Approach | Useful when | Tradeoff |
| -------- | ----------- | -------- |
| NIF | A small, bounded native operation should run inline | Native faults share the VM's OS process; blocking work can stall schedulers unless it is offloaded correctly. |
| Port or sidecar | OS-process isolation matters more than call overhead | The application owns another protocol, deployment unit, and failure boundary. |
| DREAM native process | Rust state or work should participate in BEAM messaging and supervision | Rust and BEAM share one OS process; this is not a hostile-code sandbox. |

DREAM also supports synchronous, trapping, and dirty native functions when an
inline API is the correct shape. A native process is preferable when the Rust
component owns state, needs a mailbox, or should restart under a supervisor.
See [Performance at the Rust and BEAM boundary](rust-interop/15-performance.md)
for the cost model and maintained benchmarks.

## Two ways to use it from Rust

The default `dreamvm-native` feature set includes the BEAM engine. A Rust
application can embed one or more local VMs, load BEAM modules, call them
through typed imports or `Node::eval`, and host Rust services alongside them.

A Rust-only application can select the smaller `native-processes` capability.
It keeps DREAM's local process model and the async, thread, and fiber process
homes, while leaving out bytecode execution, BIF implementations, ETS, ports,
distribution, and code loading.

```toml
[dependencies]
dreamvm-native = {
  path = "../dreamvm/crates/dreamvm-native",
  default-features = false,
  features = ["native-processes"]
}
```

This can be useful when a Rust service needs supervision, failure propagation,
and addressable stateful workers but does not need Erlang or Elixir. It does not
replace Tokio: async process homes run Rust futures on Tokio and add DREAM's
process identity and lifecycle contracts around them.

The crates are not published to crates.io yet. The path dependency above is
for a source checkout; see [Installing DREAM](install.md).

## When DREAM is a good fit

DREAM is worth evaluating when at least one of these is true:

- an Erlang or Elixir application needs a substantial Rust component without a
  separate sidecar protocol;
- a Rust service benefits from pids, mailboxes, links, monitors, registered
  names, or supervision;
- both languages should use the same request and reply terms;
- an Elixir or Erlang supervisor should own a Rust service's lifecycle;
- the application should ship its selected runtime, BEAM applications, native
  crates, and resources in one executable; or
- compatibility with OTP behavior can be checked against the same compiled
  `.beam` input during a gradual evaluation.

For a mixed application, keep frequently changed coordination and product
logic in Erlang or Elixir when hot code loading and scheduler-enforced fairness
matter. Put bounded computation, blocking libraries, or Rust-native state in
the process home that matches its execution needs. The language boundary
should follow ownership and failure behavior, not a blanket rule that one
language is faster.

## When another design is simpler

DREAM is probably not the right choice when:

- the system is already well served by stock OTP and has no native integration
  problem;
- a Rust application only needs ordinary async tasks and channels;
- OS-process or hostile-tenant isolation is required between components;
- the application depends on arbitrary third-party C NIF binaries;
- hard real-time scheduling is required;
- the important boundary is Python, a GPU runtime, or another system DREAM does
  not integrate; or
- pre-1.0 runtime and API risk is unacceptable.

DREAM is a young VM. Compatibility is tested differentially against the pinned
OTP release, but current gaps still exist. A production evaluation should use
representative BEAM code, exercise deployment and operations, and retain a path
back to stock OTP. Ordinary `.beam` modules make that comparison possible;
DREAM-specific native services still need an alternative implementation or
boundary when moving back.

## Current deployment boundaries

`dreamvm build` can assemble a self-contained executable containing a minimal,
OTP, or Elixir runtime, ordered application graphs, native Rust crates, and
`priv` resources. Mix, rebar3, and Gleam can produce application artifacts at
build time; the resulting executable does not need those tools at runtime.

Local embedded `Dream` instances have independent VM state and lifecycle, but
they share an OS process, allocator, and native code. A Rust application can
give one VM a distribution identity through `DreamConfig::named_node`, or use
`LocalCluster` to start a fixed, startup-verified full mesh of independent VMs.
Dynamic membership, seed discovery, and production reconnect policy remain
application-level topology work.

See [Known limitations](known-limitations.md) for the current compatibility and
deployment gaps.

## Try the relevant path

For a Rust-only process model:

```console
cargo run --manifest-path examples/process-homes/Cargo.toml
```

For Erlang calling a typed Rust service in a live test:

```console
cargo test --manifest-path examples/interop-testing/Cargo.toml
```

For an Elixir supervisor owning a Rust service:

```console
cd examples/supervised-counter
dreamvm build \
  --manifest dream.build.toml \
  --locked \
  --eject build/assembled \
  --output build/bin/dreamvm
mise exec -- mix test --no-start
```

The [project README](../README.md) starts with the smallest example. The
[interop guides](rust-interop/README.md) cover terms, processes, supervision,
testing, embedding, and application assembly in detail.
