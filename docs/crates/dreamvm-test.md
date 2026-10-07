# dreamvm-test

Layer: exempt (test infrastructure; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-test` is the public test facade for code that crosses the Rust and
BEAM boundary. External crates add it to `[dev-dependencies]` to load BEAM
modules, run inline Erlang or Elixir expressions, start typed test servers, and
replay committed compatibility oracles inside DREAM.

The crate uses the production VM, scheduler, mailbox, registration, messaging,
and codec paths. It does not provide a mock VM or a second protocol format.

Configured `LiveVm` startup and deadline-bearing `Vm` calls build and hand off
their schedulers on the canonical BEAM stack. Callers receive only the completed
public runtime handle; their Tokio context remains available during construction.
Thread creation failure
is typed, and construction panics retain their original panic payload.

The facade uses the production process heap, execution words, and root
inventory through the same runtime composition as `dreamvm`, including its
runtime and test dependencies.

For a self-contained module, the smallest test loads committed bytecode and
calls one exported function:

```rust
use dreamvm_test::{OwnedTerm, Vm};

let mut vm = Vm::new();
let beam = std::fs::read("tests/fixtures/math.beam")?;
vm.load_beam(&beam)?;
let result = vm.call(
    "math",
    "double",
    &[OwnedTerm::portable_small(21).unwrap()],
)?;
assert_eq!(vm.decode::<i64>(&result)?, 42);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The checked [interop testing example](../../examples/interop-testing/) pairs a
live Rust/Erlang protocol test with the committed-fixture and oracle workflow.

## Choose a VM

The facade has two execution models.

### `Vm`

Use `Vm` for module-level tests that complete one exported function call at a
time.

- `Vm::new` has no code path. It is suitable for self-contained `.beam`
  fixtures.
- `Vm::with_otp` adds installed OTP applications to the code path.
- `Vm::with_otp_root` selects an OTP installation explicitly.
- `Vm::with_elixir` adds installed OTP and Elixir applications to the code
  path.
- `Vm::with_elixir_roots` selects both installations explicitly.
- `load` and `load_beam` add an existing module.
- `load_erl` compiles and loads a short Erlang module in memory.
- `call` starts a fresh scheduler, applies one loaded entry MFA, and accepts
  and returns process-independent `OwnedTerm` values.
- `call_etf` accepts portable ETF trees for compound test inputs such as
  binaries and tuples, then returns an `OwnedTerm`.
- `call_with_timeout` applies an MFA on an owned scheduler runtime, then stops
  and joins the scheduler before returning an `OwnedTerm`. It accepts owned
  arguments. Its deadline is observed at scheduler boundaries; startup,
  teardown, or blocking native work may delay the return.
- `eval_erl` and `eval_ex` evaluate short expressions through the installed
  language modules.

The entry module passed to `Vm::call` must already be loaded. A configured code
path lazy-loads callees reached from that module; it does not make a bare OTP
module a valid entry. Use `eval_erl` for a direct expression such as
`lists:sum([1, 2, 3]).`.

Each call receives a fresh scheduler. Modules remain loaded on `Vm`, but
processes created during one call do not remain available to the next call.

### `LiveVm`

Use `LiveVm` when processes and registered names must survive across test
operations.

- `LiveVm::new`, `with_otp`, `with_otp_root`, `with_elixir`, and
  `with_elixir_roots` mirror the code-path choices above and start a persistent
  scheduler runtime.
- `node` exposes the application-facing host-runtime `Node` handle.
- `stub_server` starts a typed closure under a registered name and returns a
  `ProcessHandle` for typed calls.
- `sink`, `receive`, `try_receive`, and the assertion helpers inspect messages
  delivered through a native sink process.
- `drain` fences work accepted before the call and waits for finite runnable
  scheduler work and native mailbox delivery to quiesce. Parked processes,
  future timers, and idle services remain alive.
- `kill` asynchronously requests normal termination of a local pid and reports
  when the scheduler can no longer accept the request.
- `load_erl`, `eval_erl`, and `eval_ex` run against the persistent VM, so inline
  code can call registered native services. Each accepts an explicit timeout;
  multi-stage source operations share one deadline.

`LiveVm::start(Vm)` turns an already configured stateless facade into a
persistent runtime. This is useful after selecting an explicit root or loading
modules. It returns `TestVmError::Vm` when the configured module batch cannot
be activated atomically. It does not require a direct dependency on DREAM's
lower-level VM crate.

## Runtime contents

`with_otp` discovers an OTP root from `DREAM_OTP_ROOT`, then from `erl` on
`PATH`. `with_elixir` also discovers Elixir from `DREAM_ELIXIR_ROOT`, then from
`elixir` on `PATH`. `otp_root` and `otp_app_ebin` expose the same OTP discovery
rule to tests that need an installed application resource.

OTP discovery itself lives in the dependency-free `dreamvm-test-toolchain`
crate. Low-level workspace tests use that leaf directly when depending on this
facade would create a cycle; external tests normally use the facade functions
above.

Use `with_otp_root` when the build system already knows the OTP installation.
Use `with_elixir_roots(otp_root, elixir_root)` when it knows both. The explicit
constructors do not read environment variables, search `PATH`, or start a
toolchain subprocess, so separate tests can select different installations
without changing process-wide state.

These constructors configure module resolution. They do not execute a boot
script, start the application controller, or start kernel and stdlib
supervision trees. A test that expects a server to be running must start that
server itself.

The Elixir code-path mode can evaluate expressions through
`Code.eval_string/2`. It cannot define modules because `defmodule` depends on
the `elixir_config` ETS table created when the `:elixir` application starts.
There is no `load_ex` helper until the test facade has a booted-Elixir mode.

## Inline source and committed fixtures

`compile_erl` and `load_erl` call `erl_scan`, `erl_parse`, and
`compile:forms/2` inside DREAM. `eval_erl` calls `erl_eval`. These helpers do not
spawn `erlc` or write source files.

Use inline source for short protocol modules whose purpose is easy to see in
the test. Do not use bytecode produced by DREAM as the reference in a test of
DREAM. Compatibility tests use `.beam` fixtures and oracle results produced by
the `mise.toml`-pinned OTP toolchain. ADR 0008 owns that rule.

`Compiled` contains the declared module name and the in-memory `.beam` image.
The stateless facade loads it directly; the persistent facade uses
`erlang:load_module/2` inside the running VM.

## Hermetic in-process clusters

`TestCluster` is the per-test wrapper over `dreamvm-node`'s `LocalCluster`
(testing-experience pillar 1). It boots a startup-verified in-process full mesh
of independent DREAM VMs, runs closures against individual members, kills and
restarts members under a stable node identity, and tears everything down on
drop.

- `TestCluster::start(["a", "b", "c"]).await` boots a loopback full mesh with
  the default cookie and the test capability enabled. A bare name resolves to
  `<name>@127.0.0.1`; a name with `@` is used verbatim.
- `TestCluster::config()` sets a custom cookie, attaches a per-member `VmConfig`
  (`node_with`, re-exported `VmConfig`), or disables the test capability.
- `on(node, |handle| async { ... })` runs a closure against a member's
  host-runtime `Node` handle and returns its result. Every effect crosses the
  scheduler-owned host-op and query channels, so the observation is coherent at
  slot boundaries: there is no off-thread process-table read.
- `kill(node)` gracefully stops a member (peers observe an ordinary `nodedown`,
  the node name is released) and `restart(node)` re-boots it under the same node
  name and waits for the mesh to reconverge. This is the failover primitive.
- `sever(a, b)` severs one distribution link without stopping either node (a
  third member bridging the two stays connected to both); `partition(&[..],
  &[..])` severs every cross-group link; `heal()` reconnects every severed link
  and reconverges the mesh. This is the link-level partition fault. `peer`/
  iptables tests reach for it; here both nodes stay alive and only the link goes
  away.
- `drop_messages(from, to, count)`, `reorder_messages(from, to, window)`,
  `duplicate_messages(from, to, count)`, and `clear_link_fault(from, to)` are the
  frame-level faults: they perturb individual application messages arriving at
  `to` from `from` while the link stays up (drop the next `count`; hold each
  `window` and release reversed; deliver the next `count` twice). Only messages
  are faulted (control frames pass through) and the verbs are deterministic,
  so tests do not flake. Time-based `delay` is deferred to the virtual clock.
- `is_running(node)`, `members()`, `severed_links()`, and
  `has_test_capability()` inspect state.
- Teardown is automatic on drop; `stop().await` is the bounded, deterministic
  variant.

The surface is capability-gated at construction. A cluster built with
`test_capability(false)` returns `TestClusterError::CapabilityRequired` from
`on`, `kill`, and `restart`, modelling a production VM composition that never
opted into the test surface. The capability is decided at construction and
checked on every hook, never inferred from live VM state. In this increment the
capability is a property of the `TestCluster`; when the BEAM-facing
`dreamvm_test` veneer lands it graduates to a VM-construction flag so the module
is absent on a production VM. See `docs/design/testing/testing-experience.md`, pillar 1.

Each cluster owns its own VMs and a private EPMD lease on an OS-assigned
loopback port, so `async: true` tests never share ports. Connection-level
partition/heal and frame-level drop/reorder/duplicate are available (above); a
time-based message `delay`, byte-level corruption, and a TCP-free in-memory
transport are the remaining pillar-2 seams and are not part of this wrapper yet.
TLS members are a `DreamNode` capability the `LocalCluster` facade does not
expose.

## Typed protocols

The crate re-exports `Encode`, `Decode`, `Request`, `OwnedTerm`, the selected
encode recipe, and the public types returned by its helpers. `Node`,
`ProcessHandle`, `Atom`, and `Pid` remain nameable without adding an
implementation crate. Tests therefore use the same term conversion,
identities, and request-to-reply association as application code.

`stub_server::<R>` accepts a `FnMut(R) -> R::Reply`, starts it under a registered
atom, and returns a VM-scoped `ProcessHandle`. Mailbox delivery, registration,
monitoring, and replies use the normal runtime paths. The closure may keep
small state between calls and must be `Send + 'static`.

`#[dreamvm_test::test]` supplies a fresh `&mut Vm` created with `Vm::new`. It is
only for the no-OTP stateless case. Tests that need another constructor use a
normal `#[test]`.

All constructors use the production term authority. OTP and Elixir
installations are runtime inputs selected by the constructor.

## Differential replay

`replay` reads the shared TOML oracle format from `dreamvm-test-harness`. One
file describes arguments and expected values or exceptions for one function;
the caller supplies that module and function because the format does not store
them. Replay does not start C BEAM or compare the recorded OTP version with the
project's pin. Generate and review oracle data with the selected reference OTP,
then check its provenance in the project CI.

File, TOML, and argument parsing failures return `TestVmError`. A result that
differs from the oracle panics as a test assertion. DREAM's repository xtasks
generate and verify its own oracles against the `mise.toml` pin; external
projects own the equivalent reference-data step for their fixtures.

## Errors and assertions

`TestVmError` covers VM failures, toolchain discovery, inline source, eval,
message decoding, receive deadlines, and stopped persistent runtimes. Decode
errors retain their `ConvError` source, and oracle format errors retain an
`OracleParseError` source. `VmError` and `EvalError` remain available for
structured inspection where the underlying runtime provides it.

Use `assert_received` for the common case; it waits one second and prints the
typed failure when the assertion fails. `assert_received_within` accepts an
explicit deadline. Tests that need to inspect failures can use `receive`, which
returns `ReceiveTimeout`, `SinkStopped`, or `Decode` through `TestVmError`.
`try_receive` returns `Ok(None)` only when the sink is currently empty; a
stopped sink remains distinguishable as an error. Call `drain` before a
negative assertion when delivery may still be in flight.

## Ownership and layering

The crate is excluded from the production layer graph with the other test
infrastructure crates. External consumers use it as a development dependency;
it is not linked into a release artifact unless an application chooses to do
so explicitly.

`Vm` is synchronous and owns the runtime needed by the wrapped `dreamvm::Vm`.
`LiveVm` owns a `SchedulerRuntime` on a dedicated thread. Dropping `LiveVm`
stops and joins that runtime.

The shared oracle parser comes from `dreamvm-test-harness`, which also depends
on DREAM's committed fixture crate. This keeps one oracle format, at the cost of
a larger development-dependency graph.

## Current limitations

- The virtual clock is opt-in at construction. `LiveVm::start_with_virtual_clock`
  grants the pillar-3 `clock` capability and `LiveVm::clock` then returns a
  `TestClock` with freeze, advance, unfreeze, and compress. The plain
  constructors leave it off and `clock` returns `ClockCapabilityError`, so a
  production-shaped VM reads the real clock. `Vm` has no clock control.
- Call deadlines are cooperative. `Vm::call_with_timeout` cannot preempt a
  native operation while it blocks inside one scheduler slot. Work already
  handed to an OS thread or uncancellable blocking pool follows that facility's
  cancellation contract. Keep a test runner timeout as a final bound for native
  code under test.
- There is no booted OTP or Elixir constructor for application-controller
  tests.
- `TestCluster` covers hermetic in-process clusters (pillar 1) and the
  deterministic distribution faults of pillar 2: full-mesh startup, `on`, member
  kill/restart under a stable identity, `sever`/`partition`/`heal`, and
  frame-level `drop_messages`/`reorder_messages`/`duplicate_messages`. It does
  not cover TLS members, a time-based message `delay`, byte-level corruption, or
  a TCP-free in-memory transport. Raw-`DreamNode` and real-daemon cluster
  acceptance still live in `dreamvm-acceptance` and `dreamvm-test-epmd`.
- The BEAM-facing `dreamvm_test` veneer covers pillar 3's clock verbs and
  pillar 9's `rust/2` doubles door. There is no BEAM-facing counterpart for the
  cluster and fault verbs.
- Oracle replay applies one module and function to every entry. A richer format
  belongs in the shared oracle owner, not a crate-local parser.
- The test attribute has no OTP or Elixir options.

## Verification

The focused suite covers committed fixtures, typed decoding and resources,
oracle replay, OTP discovery, inline Erlang and Elixir, persistent message
delivery, quiescence, termination, and stateful typed stubs. Toolchain-backed
tests may skip when their external prerequisite is absent; release preflight
checks those prerequisites before running required coverage.

Run:

```console
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-test --no-deps
cargo test -p dreamvm-test --doc
cargo test -p dreamvm-test
```

Successful inline Erlang evaluation retains scanner tokens and parsed
expressions as same-backed owned roles across the live call boundary. The
existing selected encoder admits those roles directly; stateless calls keep
their existing ETF conversion. Syntax failure diagnostics retain their original
projection and formatting, and compilation still uses its original portable
form-splitting path. All stages share the original caller deadline.

Debugger support defaults to disabled, matching OTP without `+D`.
`configure_debugger(true)` explicitly enables it before calls or scheduler
construction, using the built scheduler's canonical VM registry.
