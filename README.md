# DREAM

DREAM stands for Daniel's Rusty Erlang Abstract Machine: a BEAM virtual machine
written in Rust. It runs Erlang and Elixir applications, and lets Rust services
join them as first-class BEAM processes with pids, mailboxes, links, monitors,
and supervision. It can also run standalone, giving pure Rust applications the
same process model without needing Erlang at all.

The project is pre-1.0 and currently built from source. The supported reference
toolchain is pinned in `mise.toml`; BEAM-compatible behavior is tested against
OTP 29.1.2.

## Why this matters

The BEAM process model gives every unit of work a lightweight, isolated process
with its own mailbox. When a process crashes, only that process dies, and its
supervisor restarts it with clean state. Recovery is a property of how the
system is structured rather than something each piece of code implements, which
is why BEAM systems tend to survive failures nobody planned for. DREAM brings
that model to Rust.

If you are a Rust developer familiar with Tokio, think of DREAM as a runtime
that gives every task a stable identity (pid), a dedicated message queue
(mailbox), and a policy for what happens when it fails (supervisor). Tokio
tasks share memory, so a panic in one can leave shared state inconsistent for
the rest. DREAM keeps each process's VM-managed state separate, so a restart
resets everything the VM owns for that process. Native Rust code remains
responsible for any host state it shares.
See [trust and isolation](docs/concepts/trust-and-isolation.md).

### What makes this different

A NIF runs inside its caller's BEAM process, a BEAM port connects to an external
program, and a sidecar runs as a separate service. DREAM can run Rust code as a
BEAM process with its own pid and mailbox.

|                      | NIF       | Port       | Sidecar   | DREAM    |
|----------------------|-----------|------------|-----------|----------|
| Has a pid            | No (host) | No         | No        | Yes      |
| Own mailbox          | No        | No         | No        | Yes      |
| Links and monitors   | No        | Yes (port) | No        | Yes      |
| Supervisor restarts  | No        | Yes        | External  | Yes      |
| Crash isolation      | None      | OS proc    | Network   | Process  |
| Call overhead        | ~0        | Pipe       | Network   | Message  |
| Distribution         | No        | No         | Manual    | Built-in |

What you can build with DREAM:

- **Fast BEAM execution and standalone native binaries.** Erlang and Elixir
  modules compile dynamically with a tiered Cranelift JIT, or ahead of time
  into standalone binaries with dead-code elimination and fast boot snapshots
  for locked-down environments that disallow runtime JIT code generation
  (`dreamvm build --codegen aot`; see the [assembly guide](docs/guides/assembly.md)).
- **Safe-Rust native extensions without dynamic `.so` loading.** Five of
  DREAM's seven `dreamvm-core-*` crates enforce `#![forbid(unsafe_code)]`
  crate-wide, while `dreamvm-core-heap` and `dreamvm-core-jit` enforce
  `#![deny(unsafe_code)]` outside their narrow audited allocator and
  native-code entry modules. Native Rust functions and supported Rustler NIFs
  compile and link statically right into your binary.
- **Durable keyed virtual actors (grains).** Model accounts, workflows, device
  twins, or sessions by logical ID in Rust, Elixir, or Erlang. Grains wake on
  first message, passivate when idle, prevent deadlocks on reentrant call
  chains, survive crashes with deterministic side-effect replay, and migrate
  cleanly across cluster nodes. See the
  [durable grains guide](docs/guides/durable-grains.md).
- **Capability-gated script sandboxes.** Evaluate BEAM rules in Rust with a
  capability allowlist, execution fuel, and quotas on resources tracked by the
  VM. Use a separate, OS-sandboxed process for hostile native code. See the
  [script sandbox guide](docs/guides/script-sandbox.md).
- **Deterministic cluster simulation and time-travel debugging.** Reproduce
  multi-node races on a single thread with virtual time and automatic failure
  shrinking (`dreamvm test --sim`), step backward through failures in a
  debugger (`dreamvm debug dap`), and export self-contained incident bundles.
- **Live Rust and BEAM reload.** `dreamvm dev` reloads changed `.beam` modules
  and Rust crates together while preserving native process state across safe
  layout checks.

### Who is this for?

- Rust developers who want lightweight supervised processes, actor-style
  messaging, and crash isolation.
- Elixir and Erlang teams who want to move work to Rust without giving up
  supervision, distribution, and hot code reloading.
- Mixed teams building applications where some components belong in Rust and
  others in Elixir or Erlang.

[Why DREAM](docs/concepts/why-dream.md) explains the design in more depth, including
when another approach is simpler.

## Get the source

DREAM is built from source as a single self-contained Cargo workspace (`erly-*`
foundations and `dreamvm-*` runtime crates together under `crates/`):

```console
git clone https://github.com/erly-dreamer/dreamvm.git
cd dreamvm
mise install
```

[Build from source](docs/guides/install.md#build-from-source) covers the toolchains
and what to do when a build fails.

## Run a typed Rust service

Run the native counter example:

```console
cargo run --manifest-path examples/native-counter/Cargo.toml
```

The [complete program](examples/native-counter/) starts DREAM inside a Rust
application, spawns a typed Rust *gen server* (a long-lived process that owns
some state and answers requests, the BEAM's standard building block), and calls
it through the public SDK. The caller below uses the example's imports and
service types.

```rust
let vm = Vm::start_blocking(VmConfig::new())?;
let node = vm.node();

let counter = node.spawn_service_blocking(
    ServiceSpec::typed(|| Counter { value: 0 }),
)?;
let count: Count = counter.call_blocking(
    Increment { by: 42 },
    std::time::Duration::from_secs(2),
)?;
assert_eq!(count.value, 42);

assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
```

The complete example also sends a typed cast before it prints:

```text
count: 50
shutdown: Drained
```

The example uses DREAM's `actors` profile (pids, mailboxes, links, monitors,
supervision, and async/thread process homes; add `fiber` for coroutine fibers).

After [building and installing `dreamvm`](docs/guides/install.md), create a new native
project with the same capability:

```console
dreamvm new --native sample-service
cd sample-service
cargo test
```

The generated project carries the exact SDK sources bundled with the `dreamvm`
executable, so it still builds after being copied away from your checkout.

For a new application that keeps Erlang, Elixir, or Gleam beside its Rust code,
choose that language explicitly:

```console
dreamvm new --erlang my-erlang-app
dreamvm new --elixir my-elixir-app
dreamvm new --gleam my-gleam-app
```

These starters include the language project, a typed Rust service, and the
`dreamvm.toml` used to assemble them into one executable.

### Four compilation profiles (`dreamvm`)

Start from the unified `dreamvm` crate and enable only the capabilities your
application uses. Until the crates are published to crates.io, external
projects select **one** profile using
`path = "<dreamvm-checkout>/crates/dreamvm"` (or scaffold a standalone project
with `dreamvm new --native`):

```toml
[dependencies]
# 1. Local supervised Rust actors (add "fiber" for coroutine fibers, "grains" for virtual actors)
dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors"] }

# 2. Multi-node distributed Rust actors over Erlang distribution
# dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["actors", "cluster"] }

# 3. Embedded synchronous BEAM interpreter and ScriptSandbox
# dreamvm = { path = "../dreamvm/crates/dreamvm", default-features = false, features = ["beam-core"] }

# 4. Full OTP 29, Elixir, Cranelift JIT/AOT, mTLS, grains, and Rustler SDK (default)
# dreamvm = { path = "../dreamvm/crates/dreamvm" }
```

| Profile | Native processes and supervision | Multi-node distribution | `.beam` execution | Build toolchain |
| --- | --- | --- | --- | --- |
| `actors` | Yes (Tokio async and OS threads; add `fiber` for fibers) | No | No | Rust only |
| `actors, cluster` | Yes (Tokio async and OS threads) | Yes (TCP; `tls` and `quic` opt-in) | No | Rust only (`tls` and `quic` add a C toolchain) |
| `beam-core` | Sync `ScriptSandbox` (Tokio opt-in) | Opt-in (`cluster`) | Yes (interpreter) | Rust only |
| `full` (default) | Yes (async, thread, and fiber) | Yes (TCP and mTLS; `quic` opt-in) | Yes (JIT and AOT) | Rust plus C toolchain |

To see how Rust processes map onto the runtime, work through the
[process homes guide](docs/guides/process-homes.md) or run the
[process-homes example](examples/process-homes/).

## Choose an example

Each example is a buildable project with an automated test and a `File Map`
showing which files are application code versus host scaffolding. Browse the
progressive tracks in [`examples/README.md`](examples/README.md), or jump
directly to a scenario:

| If you want to... | Start with | What it shows |
| --- | --- | --- |
| Run your first typed Rust service | [Native counter](examples/native-counter/) | Define a typed request/reply protocol, start DREAM inside Rust, and verify a clean drain. |
| Add restart policy to a Rust service | [Native supervision](examples/native-supervision/) | A failing async worker is automatically replaced behind the same registered name. |
| Use an existing Tokio runtime | [Tokio host](examples/tokio-host/) | Async startup, calls, and shutdown while DREAM borrows your application's Tokio runtime. |
| Choose between async, thread, and fiber processes | [Process homes](examples/process-homes/) | One typed protocol running across all three native process styles with a bounded thread ceiling. |
| Model keyed entities with durable virtual actors | [Durable grains](examples/durable-grains/) | Keyed virtual actors that wake on demand, survive crashes with deterministic side-effect replay, run durable reminders, and migrate schemas. |
| Evaluate BEAM rules synchronously | [Script sandbox](examples/script-sandbox/) | BEAM rule evaluation on the calling thread with capability allowlists, execution fuel, and VM memory quotas. |
| Call Erlang or Elixir functions from Rust | [Calling BEAM](examples/calling-beam/) | Typed imports and dynamic eval across all process homes, deferred replies, and typed Rust failure handling. |
| Call Erlang from Rust and Rust from Erlang | [Embedded rules](examples/embedded-rules/) | A small Erlang application compiled and embedded by Cargo into a standalone Rust binary. |
| Develop and reload Elixir from a Rust host | [Embedded Elixir](examples/embedded-elixir/) | Filesystem-backed Elixir code hot-reloading live while calling a typed Rust service on owned or borrowed Tokio runtimes. |
| Implement an OTP event handler in Rust | [Native event handler](examples/native-event-handler/) | Rust callback functions driving OTP's real `gen_event` manager with crash isolation. |
| Add Rust to a Gleam application | [Gleam service](examples/gleam-service/) | A Gleam OTP application starting, calling, and cleanly stopping a supervised Rust service. |
| Test a mixed Rust and Erlang component | [Interop testing](examples/interop-testing/) | Live inline Erlang compilation for fast tests alongside committed `.beam` fixtures checked against an OTP oracle. |
| Build a Phoenix LiveView in Rust | [Tokenboard](examples/tokenboard/) | Typed Rust LiveView assigns, events, and escaped templates served over real Phoenix HTTP and WebSocket channels. |
| Port a Rustler NIF | [Migrating Rustler NIFs](docs/guides/migrating-nifs.md) | Link an unchanged Elixir wrapper and Rustler 0.37.4 crate statically into DREAM while keeping stock OTP compatibility. |

Rust services linked into a DREAM executable can be started from ordinary
Erlang, Elixir, or Gleam supervision trees. BEAM callers use the normal
`gen_server` protocol; DREAM does not add a separate bridge protocol.

`dreamvm build` assembles mixed-language applications into standalone
executables. The generated Cargo project bundles the matching DREAM SDK
sources, so it can be copied away from the original checkout and built there.
See the [assembly guide](docs/guides/assembly.md) and
[installation requirements](docs/guides/install.md).

## Run Erlang and Elixir

A default source build includes the Erlang and Elixir standard libraries. Build
it and run the committed factorial fixture. The executable path below assumes
Cargo's default `target` directory.

```console
mise install
cargo build --release -p dreamvm-cli
./target/release/dreamvm run \
  crates/dreamvm-test-support/fixtures/factorial.beam \
  factorial:fact/1 20
```

Expected output:

```text
2432902008176640000
```

`mise install` provides the toolchains needed to build the included Erlang and
Elixir standard libraries. The resulting binary does not need a separate Erlang
or Elixir installation to run them.

The CLI also provides `erl`, `erlc`, `escript`, `ct_run`, `dialyzer`, `typer`,
`elixir`, `elixirc`, `iex`, and `mix` compatibility entry points, so an
existing Mix or rebar3 workflow runs on DREAM without being rewritten. See the
[installation guide](docs/guides/install.md) before placing them on `PATH`.

The [BEAM compatibility matrix](docs/reference/beam-compat-matrix.md) records what is
supported, module by module.

## Rust and BEAM together

The Rust SDK is designed around a few rules:

- Rust and BEAM code exchange ordinary BEAM terms and process messages.
- Values such as pids and references compose across spawning, receiving, and
  sending without implementation-specific wrappers.
- Runtime capabilities are explicit through `Node`, `Fiber`, and native call
  contexts.
- Blocking, suspension, cancellation, and shutdown behavior are visible in the
  API contract.
- External projects depend on the `dreamvm` SDK rather than DREAM's internal crates.

Start with [your first DREAM service](docs/guides/getting-started.md). The
[guides index](docs/guides/README.md) routes Rust-first and BEAM-first
workflows, from the process model through testing, assembly, and deployment.

## Current status

DREAM can boot OTP and Elixir applications, run Phoenix LiveView, participate
in distributed clusters, and execute mixed Rust/BEAM acceptance scenarios. It
also has unresolved compatibility, packaging, performance, and Rust interop
work. Treat it as a project to evaluate and pilot, not a drop-in production
default.

For the verified end-to-end scenarios and the test or example that proves each,
see [What works end-to-end today](docs/reference/what-works.md).

DREAM aims to match observable behavior on the pinned OTP release. See
[OTP implementation differences](docs/reference/otp-implementation-differences.md)
and [known limitations](docs/reference/known-limitations.md) before deploying.

## Documentation

The [Guides](docs/guides/README.md) are the primary learning path.

- [Documentation index](docs/README.md)
- [Guides](docs/guides/README.md)
- [Glossary](docs/reference/glossary.md)
- [Why DREAM](docs/concepts/why-dream.md)
- [Installation](docs/guides/install.md)
- [Known limitations](docs/reference/known-limitations.md)
- [BEAM compatibility](docs/reference/beam-compat-matrix.md)
- [Rust interop](docs/reference/rust-sdk/README.md)
- [Concepts](docs/concepts/README.md)

## Contributing

Read [CONTRIBUTING.md](CONTRIBUTING.md) and [AGENTS.md](AGENTS.md) before changing the VM. The
canonical checks are:

```console
just gate
just preflight
```

`just gate` checks integrated candidates before landing; `just preflight` runs
the full local CI sweep (preparing and verifying release prerequisites, then
running the workspace build, nextest suite, doctests, Rust SDK consumer modes,
launcher differential, and integrity checks). On a fresh checkout, install the
pinned tools first. Preflight can download missing packages for offline fixture
tests.

```console
mise install
just preflight
```

## License

Apache-2.0 (see [`LICENSE`](LICENSE) and [`NOTICE`](NOTICE); contributions
follow the inbound `Apache-2.0 OR MIT` clause in
[`CONTRIBUTING.md`](CONTRIBUTING.md)).
