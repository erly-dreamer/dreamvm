# Glossary

Use this glossary to connect the names you see in Rust APIs, Erlang and Elixir
code, and DREAM commands. For instance, a `Pid` in Rust addresses the same
kind of process that `self()` identifies in Erlang or Elixir.

Jump to: [The runtime](#the-runtime) |
[Processes and messages](#processes-and-messages) |
[Supervision](#supervision) | [Terms](#terms) |
[Scheduling](#scheduling) | [DREAM's own terms](#dreams-own-terms) |
[Testing and compatibility](#testing-and-compatibility) |
[Building DREAM](#building-dream)

## The runtime

**BEAM** is the virtual machine that executes compiled Erlang, Elixir, and
Gleam modules. Their compilers produce `.beam` files that DREAM can load
from either the CLI or an embedded Rust VM.

**OTP** (Open Telecom Platform) is the collection of libraries and design
patterns shipped with Erlang. When an Elixir application uses `GenServer` or
a Rust service answers an Erlang `gen_server:call/2`, they use OTP's
request/reply protocol.

**`gen_server`** is OTP's behaviour for a process that owns state and
handles requests one at a time. Elixir calls it `GenServer`. A BEAM client
can use the same call and cast APIs with a DREAM typed service.

**Application** is OTP's unit of packaging. It groups named modules, their
dependencies, and configuration. An application can be a library or start a
supervision tree. The [assembly guide](../guides/build-and-ops/01-single-binary-and-snapshots.md) shows how to
include one in an executable.

**Hot code loading** replaces a module while the VM runs. A process can
continue in old code through local calls and enter the current version on a
fully qualified call to the module. For production Rust code, deploy a new
executable. During development, `dreamvm dev` can reload native code too.

**AOT / JIT** are two ways to turn BEAM bytecode into native machine code.
Just-in-time (JIT) compilation translates hot functions while the program
runs. Ahead-of-time (AOT) compilation does that work when `dreamvm build`
assembles the executable. The `aot-only` mode omits the runtime compiler,
and `aot-closed` disables hot code loading.

**ERTS** (Erlang Run-Time System) is the emulator and supporting runtime
distributed with OTP. DREAM can run the release's applications in its own
VM. The [Mix release reference](operations/mix-releases.md) explains how
the launch script selects the runtime.

**erly** is the family of standalone Rust libraries for BEAM formats and
protocols. For example, Rust code can decode an ETF message without starting
a VM. See the [standalone crate guide](../guides/standalone-erly-crates.md).

**VM**: one running DREAM virtual machine. In Rust, the `Vm` value owns it,
and dropping or stopping that value tears it down. Several VMs can run in one
OS process with independent state.

**node**: a VM with an identity on a cluster (`name@host`).

**`Node`**: the Rust handle for spawning processes, sending messages, and
making calls into a VM. Cheap to clone. This documentation writes "node" for
the cluster sense and `Node` for the handle.

## Processes and messages

**Process** is an independently scheduled actor with its own mailbox and pid.
Many processes run inside one OS process. In DREAM, a process can run BEAM
bytecode or Rust code and exchange messages with either kind of neighbor.

**pid** (process identifier) addresses one running process. Erlang and Elixir
return it from `self()`, and Rust exposes it as `Pid`. A restarted process
gets a new pid, even if it registers the same name.

**Mailbox** is a process's incoming message queue. It has no message-count
cap, so memory use can grow if messages arrive faster than the process reads
them.

**Message** is a value sent to a process's mailbox. BEAM processes receive
their own copy of a term, though large immutable binaries can share backing
storage. Rust actors can decode incoming terms into Rust types.

**Call / cast / info** are the message forms a `gen_server` handles. A
*call* requests a reply. A *cast* sends a request and lets the sender
continue without confirmation that the server handled it. An *info* message
is an ordinary message outside either protocol. A Rust typed service
accepts the same call and cast envelopes as an Erlang `gen_server` or Elixir
`GenServer`. See [Messaging](../guides/actors/01-why-processes-and-first-actor.md).

**Registered name** is an atom bound to a process. A caller can use the
same name after a restart once the replacement registers it.

**Link** connects two processes so each receives an exit signal when the
other dies. Supervisors use links to learn when children exit.

**Monitor** watches a process in one direction. When the target exits, its
watcher receives a `DOWN` message with the reason.

**Exit signal / exit reason** describe how one process learns that another
has stopped. The reason is a term such as `normal`, `shutdown`, or an error.
A supervisor uses it along with the child's restart policy.

**trap_exit** is a process flag that turns trappable exit signals into
mailbox messages. A supervisor can inspect a child's exit reason this way.

**Let it crash**: the practice of not defensively handling errors a process
cannot meaningfully recover from, and letting a supervisor restart it with
clean state instead. See
[Errors and process lifecycle](../guides/actors/03-supervision-and-failure.md).

## Supervision

**Supervisor** is a process that starts children, watches for their exits,
and restarts them according to each child's policy. A supervised Rust
worker can get a fresh pid after a crash just as an Erlang or Elixir worker
can.

**Child specification**: the data describing one supervised child: how to
start it, its restart type, and how long it gets to shut down.

**Restart type**: `permanent` (always restart), `transient` (restart only on
abnormal exit), or `temporary` (never restart).

**Restart intensity**: the budget, such as "at most 3 restarts in 60 seconds".
A supervisor that exceeds this budget terminates, so its own supervisor
can decide what to restart.

**Supervision tree**: the nested structure of supervisors and workers that
makes up an application.

## Terms

**Term**: any BEAM value: an atom, integer, float, binary, list, tuple, map,
pid, reference, or port.

**Atom** is a named constant, such as Erlang's `ok` or Elixir's `:ok`.
Like a Rust enum variant, an atom can tag a result or message. The VM keeps
each distinct name for its lifetime, so use strings or binaries for
unbounded input such as user IDs.

**Binary**: a byte sequence, the usual representation for strings and raw
data. Large binaries are shared by reference rather than copied.

**Tuple** is a fixed-size ordered group. The first element of a tagged
tuple identifies its meaning, as in Erlang's `{ok, Value}` or Elixir's
`{:ok, value}`.

**Map**: a key/value collection, written `#{key => value}` in Erlang and
`%{key: value}` in Elixir.

**ETF** (External Term Format) encodes BEAM values as bytes for storage or
exchange. An Erlang tuple encoded with `term_to_binary/1` or its Elixir
equivalent, `:erlang.term_to_binary/1`, can be decoded in Rust.

**ETS** (Erlang Term Storage) holds terms in process-owned, in-memory tables.
The table's access mode determines who can read or write it. Erlang's
`ets` module, Elixir's `:ets`, and Rust callers using typed imports can
access the same table inside a VM. See [Shared state](../guides/actors/05-shared-state.md).

**Codec**: in DREAM, the `Encode` and `Decode` derives that convert Rust types
to and from terms. See [Messages and terms](../guides/actors/02-messages-terms-and-codecs.md).

## Scheduling

**Tokio** is a runtime for asynchronous Rust code. Its worker threads can
run other tasks while one waits for a socket or timer.

**Scheduler**: a thread that runs processes. The BEAM runs many processes on a
small number of scheduler threads.

**Reduction** is a unit the VM uses to budget how much work a process can do
in one scheduler turn. When runnable BEAM code spends its budget, the
scheduler can give another process a turn. Native Rust functions can charge
for work too. A reduction has no fixed duration in milliseconds.

**Dirty scheduler** is OTP's term for a worker that runs longer native
operations off a normal scheduler. DREAM can offload blocking I/O and native
callbacks. Its reported dirty CPU scheduler count is a compatibility setting,
as described in [VM tuning](operations/vm-tuning.md).

**Yield**: giving up the scheduler thread so other processes can run.

## DREAM's own terms

**Native process**: a DREAM process whose body is Rust rather than BEAM
bytecode. It has a pid, a mailbox, links, monitors, and supervision like any
other process.

**Process home** is the execution context for a Rust process. In the async
home, a VM scheduler polls a Rust future. The thread home gives the process
a dedicated OS thread for blocking work. The fiber home lets sequential Rust
code suspend and resume on a VM scheduler. BEAM callers can address all
three by pid. See [Process homes](../guides/actors/04-process-homes.md).

**Fiber** is a Rust coroutine with its own stack. A call such as
`Fiber::recv` can park that coroutine while the scheduler runs other
processes. A blocking OS call made directly from the fiber holds up the
scheduler thread.

**Typed service**: a long-lived native process implementing `TypedGenServer`,
whose protocol is checked at compile time on the Rust side. BEAM callers see an
ordinary `gen_server`.

**Grain (virtual actor)** is an actor you address by type and key, such as
a counter for a particular trail. Callers keep using that address as its
worker starts, stops, or moves. Rust defines grains with `GrainSpec` or
`SyncGrainSpec`, Elixir with `DreamVM.Grain`, and Erlang with `dreamvm_grain`.
The [durable grains guide](../guides/grains/README.md) explains the storage
choices.

**Activation** is one running instance of a grain, with its own pid. When an
idle worker stops, a later call to the same key can start a new activation
and restore the state saved for that key.

**`ProcessHandle`**: a VM-scoped handle to a spawned process. Carries which VM
owns the process, so a handle cannot reach a same-numbered pid in a different
VM.

**BIF** (built-in function) is a function the VM provides to BEAM code.
Erlang's `self()` is a BIF. In DREAM, Rust can expose a function with
`#[bif]`. The call runs with the caller's process identity.

**NIF** (Native Implemented Function) is a function in a native library that
a BEAM module calls. Standard Erlang/OTP loads libraries built to its C NIF
ABI, including libraries written in Rust with Rustler. To use one in DREAM,
check the [NIF migration guide](../guides/polyglot/07-migrating-rustler-nifs.md) for supported
ways to rebuild it from source.

**Resource**: an opaque, reference-counted handle to Rust state that BEAM code
can hold and pass back. Node-local: it cannot cross distribution.

**Typed import**: a Rust signature standing for a BEAM function, declared with
`#[beam_module]` and `#[import]` so Rust can call it with checked types. See
[Calling BEAM from Rust](../guides/polyglot/03-calling-beam-from-rust.md).

**Rustler**: the established library for writing Erlang NIFs in Rust. DREAM
ships a compatibility *shim* that builds an unmodified Rustler 0.37.4 crate
against DREAM. See [Migrating NIFs](../guides/polyglot/07-migrating-rustler-nifs.md).

**ScriptSandbox**: DREAM's synchronous, capability-gated BEAM evaluator for
running untrusted tenant rules or expressions on the calling Rust thread with
strict reduction fuel, binary memory caps, and allowlisted BIF surfaces. See
[Script sandbox](../guides/sandboxing.md).

**VmIsolate**: DREAM's isolated VM instance (`VmIsolate`,
`IsolateConfig`) for bounding per-tenant memory quotas, atom-table growth,
reduction fuel, and default-deny virtual I/O inside one OS process. See
[Trust and isolation](../concepts/trust-and-isolation.md) and
[Sandbox and isolate reference](rust-sdk/sandbox.md).

**ShadowRing / FlightRing**: DREAM's debugging rings. `ShadowRing` retains
recent tail-call frames per actor once armed explicitly
(`dreamvm_debug:shadow_stack/1,2` or `dreamvm debug arm-shadow`) or
automatically on a qualifying crash or restart, so crashes inside
tail-recursive loops keep caller history. `FlightRing` is a per-scheduler ring
buffer of recent scheduling, message, and incident events included in CBOR
crashdumps. See
[Debugging](../guides/observability-and-debugging/03-time-travel-and-forensics.md) and
[Observability](../guides/observability-and-debugging/01-metrics-logging-and-top.md).

**SimCluster** is the Rust test harness (`dreamvm_test::SimCluster`) for
running several simulated nodes together. BEAM projects can run scenarios
with `dreamvm test --sim`. The [simulation guide](../guides/testing-and-sim/02-deterministic-simulation.md)
covers fault injection and replay.

**Virtual time** is the simulation's clock. When every simulated process is
waiting, the clock can jump to the next timer or network delivery. A test
can exercise a minute-long timeout without waiting a minute on the host.

**Embedding**: running DREAM inside a Rust application that owns `main()`,
rather than launching the VM as the top-level program. See
[Start from Rust](../guides/start/02-start-from-rust.md).

**Assembly**: building a mixed-language application into one standalone
executable (`build/<name>`), configured by `dreamvm.toml`. See
[Application assembly](../guides/build-and-ops/01-single-binary-and-snapshots.md).

**Runtime profile**: which standard libraries an assembled executable bundles:
`none`, `minimal`, `otp`, or `elixir`.

**`dreamvm.toml`**: DREAM's single unified configuration file covering project
assembly, Cargo invocation, build codegen, development hot reload, toolchain
overrides, deterministic simulation scenarios, profiles, target overrides, and
VM runtime settings (with optional unbundled local overrides in
`dreamvm.local.toml`). See the
[unified `dreamvm.toml` configuration reference](configuration.md).

## Testing and compatibility

**Differential test**: a test that runs the same input on DREAM and on the
pinned OTP release and requires identical results. DREAM's primary evidence
that a compatibility claim is true rather than assumed.

**Acceptance test**: a test that builds a real executable, starts it as an OS
process, and drives it from outside. See
[Testing from BEAM](../guides/testing-and-sim/01-testing-rust-and-beam.md).

**Oracle**: the reference implementation a differential test compares against,
normally the pinned OTP release.

**Fixture**: committed `.beam` files compiled from source against the pinned
OTP, used so bytecode tests run against real bytecode rather than mocks.

**EPMD** (Erlang Port Mapper Daemon) maps a node's name to its distribution
port on a host. A peer first asks EPMD for the port, then connects to the
node itself. DREAM can host EPMD or use an existing daemon.

**Cookie** is the shared secret nodes use to authenticate an Erlang
distribution connection. A node that successfully connects is a full peer.
Use TLS when the connection also needs encryption.

## Building DREAM

**Cargo** is Rust's build tool and package manager. It reads `Cargo.toml`,
resolves dependencies, and builds and tests the package.

**Crate** is a unit the Rust compiler builds, such as a library or an
executable. One Cargo package can contain both a library crate and a binary
crate that uses it.

**ebin** is an OTP application's directory of compiled `.beam` modules and
its `.app` application descriptor. Add the `ebin` directory to the VM's
code path when you want it to find a compiled module.

**rebar3** is Erlang's build tool. It reads `rebar.config`, resolves
dependencies, and compiles modules into `ebin`. It fills much the same role
for Erlang projects as Mix does for Elixir and Cargo does for Rust.

**mise**: the version manager DREAM uses to pin exact Rust, Erlang, Elixir,
and Gleam toolchains. It reads `mise.toml` at the repository root; `mise
install` fetches them and `mise current` shows what is active.

**just**: a command runner, similar to `make`. `justfile` holds the canonical
recipes; `just gate` is the pre-commit check and `just preflight` the full
local CI sweep.

## Where to go next

- [Guides](../guides/README.md): the learning path.
- [Coming from Rust](../guides/start/02-start-from-rust.md): BEAM ideas explained in Rust
  terms.
- [Coming from Erlang or Elixir](../guides/start/03-start-from-beam.md): Rust ideas
  explained in BEAM terms.
