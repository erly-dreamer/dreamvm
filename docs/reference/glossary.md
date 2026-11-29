# Glossary

DREAM sits between two ecosystems, so its documentation uses vocabulary from
both, plus a few terms of its own. This page defines them in one place.

If a word here is already familiar from Erlang or Elixir, it means the same
thing in DREAM unless the entry says otherwise.

## The runtime

**BEAM**: the virtual machine Erlang and Elixir run on. Also used loosely for
the whole ecosystem ("BEAM languages", "BEAM code"). DREAM is a BEAM-compatible
VM written in Rust: it runs the same compiled bytecode and matches pinned OTP
behavior on it.

**OTP**: the standard library and framework shipped with Erlang, including
`gen_server`, supervisors, and applications. DREAM runs the real OTP libraries
rather than reimplementations.

**`gen_server`**: OTP's standard shape for a long-lived process that owns some
state and answers requests. It handles *calls* (request/reply), *casts*
(fire-and-forget), and *info* messages, and it is what most stateful BEAM code
is built from. A DREAM typed service is a `gen_server` to any BEAM caller.

**Application**: OTP's unit of packaging and startup: a named bundle of
modules with a supervision tree, its own configuration environment, and a
declared start order relative to other applications. `kernel`, `stdlib`, and
your own code are all applications. See
[Coming from Rust](../guides/coming-from-rust.md) and
[Application assembly](../guides/assembly.md).

**Hot code loading**: replacing a module's code in a running system without
stopping it. The VM keeps two versions of a module live, so processes finish
their current call on the old one and pick up the new one on their next call.
DREAM supports this for BEAM modules; compiled Rust is linked into the
executable and is replaced by deploying a new binary (or reloaded in `dreamvm
dev`).

**AOT / JIT**: two ways DREAM executes BEAM bytecode as native machine code.
**JIT** (Cranelift Tier-1 and Tier-2) compiles hot BEAM functions at runtime by
default. **AOT** (`dreamvm build --codegen aot|aot-only|aot-closed`) compiles
BEAM modules into native `.text` object code at build time; `aot-only` omits
the JIT compiler from the final executable, and `aot-closed` enables
closed-world direct calls without runtime hot code reload.

**ERTS**: the Erlang Run-Time System: the C emulator and its supporting
runtime, distributed with OTP. DREAM replaces ERTS, which is why a Mix release
that runs on DREAM is built with `include_erts: false`.

**erly**: the standalone foundation crates DREAM is built on (providing
identity types, `.beam` parsing, ETF codecs, release parsing, crashdump
parsing, and related BEAM primitives). They live inside the DREAM workspace
under `crates/erly-*` and can also be used directly from Rust without booting a
VM. See [Standalone `erly-*` crates](../guides/standalone-erly-crates.md).

**VM**: one running DREAM virtual machine. In Rust, the `Vm` value owns it,
and dropping or stopping that value tears it down. Several VMs can run in one
OS process with independent state.

**node**: a VM with an identity on a cluster (`name@host`).

**`Node`**: the Rust handle for spawning processes, sending messages, and
making calls into a VM. Cheap to clone. This documentation writes "node" for
the cluster sense and `Node` for the handle.

## Processes and messages

**Process**: the unit of concurrency and isolation, scheduled by the VM rather
than the OS. Lightweight enough to run thousands or millions at once, with its
own mailbox and no shared memory.

**pid**: a process identifier. The address you send messages to.

**Mailbox**: a process's incoming message queue. Unbounded, which means a
process that receives faster than it consumes accumulates rather than failing;
see [Performance and scheduling](../guides/performance.md).

**Message**: a BEAM term sent to a mailbox. Copied to the receiver rather than
shared, so the sender and receiver never touch the same memory.

**Call / cast / info**: the three message shapes. A *call* is a request that
waits for a reply; a *cast* is fire-and-forget; an *info* message is a plain
term with no OTP envelope around it. See [Messaging](../guides/messaging.md).

**Registered name**: an atom a process is registered under, so callers can
reach it without holding its pid. Because the name resolves at send time, it
keeps working after a supervisor replaces the process.

**Link**: a symmetric connection between two processes. If either exits
abnormally, the other receives the same exit signal and dies too, unless it
traps exits.

**Monitor**: a one-directional watch. When the monitored process exits, the
watcher receives a `DOWN` message instead of dying.

**Exit signal / exit reason**: what a process terminates with. `normal` and
`shutdown` are graceful; anything else is abnormal, which is what restart
policies react to.

**trap_exit**: a process flag that converts incoming exit signals into
ordinary messages, so the process can clean up instead of dying. How
supervisors are built.

**Let it crash**: the practice of not defensively handling errors a process
cannot meaningfully recover from, and letting a supervisor restart it with
clean state instead. See
[Errors and process lifecycle](../guides/errors-and-lifecycle.md).

## Supervision

**Supervisor**: a process whose job is starting other processes and restarting
them according to a declared policy.

**Child specification**: the data describing one supervised child: how to
start it, its restart type, and how long it gets to shut down.

**Restart type**: `permanent` (always restart), `transient` (restart only on
abnormal exit), or `temporary` (never restart).

**Restart intensity**: the budget, such as "at most 3 restarts in 60 seconds".
Exceeding it makes the supervisor give up and terminate, escalating the failure
rather than looping forever.

**Supervision tree**: the nested structure of supervisors and workers that
makes up an application.

## Terms

**Term**: any BEAM value: an atom, integer, float, binary, list, tuple, map,
pid, reference, or port.

**Atom**: an interned constant identified by its name, written `ok` in Erlang
and `:ok` in Elixir. Atoms are never garbage collected, so creating them from
untrusted input can exhaust the atom table.

**Binary**: a byte sequence, the usual representation for strings and raw
data. Large binaries are shared by reference rather than copied.

**Tuple**: a fixed-size ordered group, written `{ok, Value}`. A *tagged tuple*
uses its first element as a discriminator.

**Map**: a key/value collection, written `#{key => value}` in Erlang and
`%{key: value}` in Elixir.

**ETF**: External Term Format, the binary encoding used to send terms between
nodes and to store them.

**ETS**: Erlang Term Storage, the BEAM's in-memory table store. Tables are
owned by a process and read by others, with terms copied in and out. DREAM
implements ETS for BEAM code; Rust code reaches ETS through typed imports.
See [Shared state](../guides/shared-state.md).

**Codec**: in DREAM, the `Encode` and `Decode` derives that convert Rust types
to and from terms. See [Messages and terms](../guides/messages-and-terms.md).

## Scheduling

**Scheduler**: a thread that runs processes. The BEAM runs many processes on a
small number of scheduler threads.

**Reduction**: the unit of work budget. A process is charged reductions and
yields when its budget is spent. BEAM bytecode charges reductions
automatically, and native `#[bif]` functions calibrate their live scheduler
reduction cost automatically from observed CPU time and input size (starting at
1 reduction, with `ctx.charge_bytes`, `ctx.charge_items`, and `ctx.charge_work`
available when internal work scales beyond the input). See
[Performance and scheduling](../guides/performance.md).

**Dirty scheduler**: a separate pool for work that would otherwise monopolize
a normal scheduler thread. `dirty_cpu` is for CPU-heavy work and `dirty_io` for
blocking I/O.

**Yield**: giving up the scheduler thread so other processes can run.

## DREAM's own terms

**Native process**: a DREAM process whose body is Rust rather than BEAM
bytecode. It has a pid, a mailbox, links, monitors, and supervision like any
other process.

**Process home**: where a native process's Rust body executes: **async** (a
future polled on a VM scheduler thread with Tokio's context entered for timers
and I/O), **thread** (a dedicated OS thread), or **fiber** (a coroutine
stack on a VM scheduler thread). The home changes what may block and how the
process yields, but not its BEAM-visible identity. See
[Process homes](../guides/process-homes.md).

**Fiber**: the process home that runs sequential, blocking-looking Rust on a
scheduler thread, parking rather than blocking. Only `Fiber` methods yield.

**Typed service**: a long-lived native process implementing `TypedGenServer`,
whose protocol is checked at compile time on the Rust side. BEAM callers see an
ordinary `gen_server`.

**Grain (virtual actor)**: an identity-addressed durable actor (`GrainSpec` /
`SyncGrainSpec` in Rust, `DreamVM.Grain` in Elixir, `dreamvm_grain` in Erlang)
that activates on demand by logical key, persists state and side-effect
receipts, passivates when idle, and migrates across nodes under epoch fencing
without callers tracking physical PIDs. See
[Virtual actors](../concepts/virtual-actors.md) and
[Durable grains](../guides/durable-grains.md).

**`ProcessHandle`**: a VM-scoped handle to a spawned process. Carries which VM
owns the process, so a handle cannot reach a same-numbered pid in a different
VM.

**BIF**: built-in function. In DREAM, a Rust function exposed to BEAM code
with `#[bif]` or `#[bif(typed)]`. It runs as part of the caller's process and
has no pid of its own. Also called a *native function*.

**NIF**: Natively Implemented Function, Erlang's C mechanism for native code,
usually loaded from a shared object. DREAM does not load NIF shared objects; it
links native code into the executable instead.

**Resource**: an opaque, reference-counted handle to Rust state that BEAM code
can hold and pass back. Node-local: it cannot cross distribution.

**Typed import**: a Rust signature standing for a BEAM function, declared with
`#[beam_module]` and `#[import]` so Rust can call it with checked types. See
[Calling BEAM from Rust](../guides/calling-beam-from-rust.md).

**Rustler**: the established library for writing Erlang NIFs in Rust. DREAM
ships a compatibility *shim* that builds an unmodified Rustler 0.37.4 crate
against DREAM. See [Migrating NIFs](../guides/migrating-nifs.md).

**ScriptSandbox**: DREAM's synchronous, capability-gated BEAM evaluator for
running untrusted tenant rules or expressions on the calling Rust thread with
strict reduction fuel, binary memory caps, and allowlisted BIF surfaces. See
[Script sandbox](../guides/script-sandbox.md).

**VmIsolate**: DREAM's isolated VM instance (`VmIsolateBuilder`,
`VmIsolateConfig`) for bounding per-tenant memory quotas, atom-table growth,
reduction fuel, and default-deny virtual I/O inside one OS process. See
[Trust and isolation](../concepts/trust-and-isolation.md) and
[Sandbox and isolate reference](rust-sdk/sandbox.md).

**ShadowRing / FlightRing**: DREAM's debugging rings. `ShadowRing` retains
recent tail-call frames per actor once armed explicitly
(`dreamvm_debug:shadow_stack/1,2` or `dreamvm debug arm-shadow`) or
automatically on a qualifying crash or restart, so crashes inside
tail-recursive loops keep caller history. `FlightRing` is a per-scheduler ring
buffer of recent scheduling, message, and incident events included in CBOR
crashdumps. (In `dreamvm.toml`, `[observability]` `flight_ring_events` and
`shadow_stack_on_crash` are resolved in `dreamvm config effective` for host/SDK
consumers rather than wired by `dreamvm daemon` startup today.) See
[Debugging](../guides/debugging.md) and
[Observability](../guides/observability.md).

**SimCluster**: DREAM's public Rust deterministic multi-node simulation API
(`dreamvm_test::SimCluster`, paired with `dreamvm test --sim` and
`[[test.sim]]`) with virtual time, fault injection (`dreamvm_sim`), and
automatic counterexample shrinking into `.sim.cbor` replay files. See
[Deterministic simulation](../guides/deterministic-simulation.md).

**Embedding**: running DREAM inside a Rust application that owns `main()`,
rather than launching the VM as the top-level program. See
[Embedding DREAM](../guides/embedding.md).

**Assembly**: building a mixed-language application into one standalone
executable (`build/<name>`), configured by `dreamvm.toml`. See
[Application assembly](../guides/assembly.md).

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
[Testing from BEAM](../guides/testing-from-beam.md).

**Oracle**: the reference implementation a differential test compares against,
normally the pinned OTP release.

**Fixture**: committed `.beam` files compiled from source against the pinned
OTP, used so bytecode tests run against real bytecode rather than mocks.

**EPMD**: the Erlang Port Mapper Daemon, which tells a connecting node which
port a named node listens on. DREAM can use an external one or run its own.

**Cookie**: the shared secret authenticating a distribution handshake. It is
authentication, not authorization: any node that connects is a full peer.

## Building DREAM

**mise**: the version manager DREAM uses to pin exact Rust, Erlang, Elixir,
and Gleam toolchains. It reads `mise.toml` at the repository root; `mise
install` fetches them and `mise current` shows what is active.

**just**: a command runner, similar to `make`. `justfile` holds the canonical
recipes; `just gate` is the pre-commit check and `just preflight` the full
local CI sweep.

## Where to go next

- [Guides](../guides/README.md): the learning path.
- [Coming from Rust](../guides/coming-from-rust.md): BEAM ideas explained in Rust
  terms.
- [Coming from Erlang or Elixir](../guides/coming-from-beam.md): Rust ideas
  explained in BEAM terms.
