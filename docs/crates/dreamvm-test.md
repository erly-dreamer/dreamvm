# dreamvm-test

Layer: exempt (test infrastructure; see ADR 0001 and `layer_excluded_crates`)

`dreamvm-test` is the public test facade for code that crosses the Rust and
BEAM boundary. External crates add it to `[dev-dependencies]` to load BEAM
modules, run inline Erlang or Elixir expressions, start typed test servers, and
replay committed compatibility oracles inside DREAM.

The crate drives the production runtime through `dreamvm-host-runtime`: the
same `Vm`, `Node`, scheduler, mailbox, registration, messaging, and codec paths
an embedding application uses. It does not provide a mock VM or a second
protocol format.

For a self-contained module, the smallest test loads committed bytecode and
calls one exported function:

```rust
use dreamvm_test::Vm;

let mut vm = Vm::new();
let beam = std::fs::read("tests/fixtures/math.beam")?;
vm.load_beam(&beam)?;
let result: i64 = vm.call_typed("math", "double", (21_i64,))?;
assert_eq!(result, 42);
# Ok::<(), Box<dyn std::error::Error>>(())
```

The checked [interop testing example](../../examples/interop-testing/) pairs a
live Rust/Erlang protocol test with the committed-fixture and oracle workflow.

## Choose a VM

The facade has three execution models.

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
- `Vm::with_embedded_archives` configures one or more in-memory
  `EmbeddedArchive` bundles for stateless calls, `LiveVm`, and oracle replay.
- `Vm::with_embedded_otp` and `Vm::with_embedded_elixir` (behind the optional,
  default-off `embedded-otp` and `embedded-elixir` Cargo features) build
  hermetic VMs backed by `dreamvm-embedded-bundles`, requiring no on-disk Erlang
  or Elixir installation.
- `Vm::boot_many` builds multiple independent `Vm` configurations in one step.
- `load` and `load_beam` add an existing module.
- `load_erl` compiles and loads a short Erlang module in memory.
- `call` starts a fresh runtime with the configured modules, applies one
  exported function, and stops the runtime. Arguments and the result are
  process-independent `OwnedTerm` values (constructible directly via `From`
  from integers, booleans, `&str`, `String`, `Atom`, `Pid`, `Vec<T>`, `Option<T>`,
  and tuples). It uses a 60 second deadline.
- `call_typed` and `call_typed_with_timeout` accept ergonomic [`CallArgs`] (`()`,
  1- to 12-element tuples of `Encode` values, or `OwnedTerm` slices) and decode
  the result directly as `R: Decode` (also available on `LiveVm`).
- `call_with_timeout` is `call` with an explicit deadline covering startup,
  execution, and the reply wait. The deadline is observed at scheduler slot
  boundaries; blocking native work or teardown may delay the return.
- `compare_with_otp`, `assert_matches_otp`, and `compare_with_otp_eval` run the
  same call or expression on DREAM and on a warm canonical C-BEAM worker pool
  (`OtpOracle`) and compare results or exceptions under exact BEAM equality.
- `eval_erl`, `eval_ex`, and their `_with` variants evaluate short expressions
  through the installed language modules, optionally with Rust-supplied
  variable bindings.
- `decode` converts a result into a Rust value.

A module on the configured code path is loaded on first reference, including
the entry module itself. Use `eval_erl` for a direct expression such as
`lists:sum([1, 2, 3]).`.

Each call receives a fresh runtime. Modules remain configured on `Vm`, but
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
  `sink` is the sink's registered name and `sink_pid` its pid; both work as
  send destinations from Rust and from BEAM code.
- `kill` sends an untrappable `kill` exit signal to a local pid. The signal is
  asynchronous, so a test that needs the process gone waits for an observable
  effect, such as `receive` reporting `SinkStopped` for the sink.
- `load_beam`, `compile_erl`, `load_erl`, `eval_erl`, and `eval_ex` run against
  the persistent VM, so inline code can call registered native services. Each
  source helper accepts an explicit timeout; multi-stage source operations share
  one deadline. `compile_erl` and `load_erl` share the process-local
  content-hashed compilation cache when the VM has an OTP code path.
- `drain_resource_finalizers` runs the destructors of resources whose last
  handle was dropped, before a resource-count assertion.
- `stop` drains the runtime and reports how shutdown ended; dropping the
  `LiveVm` stops it as well.

`LiveVm::start(Vm)` turns an already configured stateless facade into a
persistent runtime. This is useful after selecting an explicit root or loading
modules. It returns `TestVmError::Boot` when the runtime or a staged module
cannot start, and `TestVmError::Spawn` when the sink cannot register.

### `SimVm`

Use `SimVm` for scheduling-sensitive tests that must be reproducible. It runs
modules on single-threaded simulated schedulers whose interleavings, pid
assignment, and timer wakeups are fixed by a seed. Time is virtual:
`advance_timers_to` moves it without sleeping, and `run_until_quiescent` runs
until no process is runnable. `assert_deterministic_across_seeds` runs a
scenario twice per seed and fails when any two runs disagree.
`live_resource_count`, `assert_resource_live_count`, and
`assert_resource_live_delta` check owner-bound resource lifecycles.

## Runtime contents

`with_otp` discovers an OTP root from `DREAM_OTP_ROOT`, then from `erl` on
`PATH`. `with_elixir` also discovers Elixir from `DREAM_ELIXIR_ROOT`, then from
`elixir` on `PATH`. `otp_root` and `otp_app_ebin` expose the same OTP discovery
rule to tests that need an installed application resource, and `elixir_root`
exposes the Elixir rule.

OTP discovery itself lives in the dependency-free `dreamvm-test-toolchain`
crate. Low-level workspace tests use that leaf directly when depending on this
facade would create a cycle; external tests normally use the facade functions
above.

Use `with_otp_root` when the build system already knows the OTP installation.
Use `with_elixir_roots(otp_root, elixir_root)` when it knows both. The explicit
constructors do not read environment variables, search `PATH`, or start a
toolchain subprocess, so separate tests can select different installations
without changing process-wide state.

These constructors configure module resolution; they start no application.
`Vm::start_application(name)` starts an application and its dependencies when
the runtime boots, as `application:ensure_all_started/1` does. A test that
expects another server to be running must start that server itself.

`LiveVm::with_elixir` and `with_elixir_roots` start the `elixir` application,
so `eval_ex` can define modules with `defmodule` and later calls reach them.
The stateless `Vm::with_elixir` evaluates expressions through
`Code.eval_string/2` but defines no modules unless it is given
`.start_application("elixir")`, because `defmodule` needs the `elixir_config`
table that application creates. There is no `load_ex` helper; define a module
with `eval_ex` on a `LiveVm`.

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
  so tests do not flake. A time-based `delay` is not provided.
- `is_running(node)`, `members()`, `severed_links()`, and
  `has_test_capability()` inspect state.
- Teardown is automatic on drop; `stop().await` is the bounded, deterministic
  variant.

The surface is capability-gated at construction. A cluster built with
`test_capability(false)` returns `TestClusterError::CapabilityRequired` from
`on`, `kill`, and `restart`, modelling a production VM composition that never
opted into the test surface. The capability is decided at construction and
checked on every hook, never inferred from live VM state. The capability is a
property of the `TestCluster`; there is no BEAM-visible test module. See
`docs/design/testing/testing-experience.md`, pillar 1.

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

`#[dreamvm_test::test]` supports `&mut Vm`, `&mut LiveVm`, and `&mut SimVm`
parameters with optional environment (`otp`, `elixir`, `embedded_otp`,
`embedded_elixir`) and deterministic simulation (`sim`, `schedulers = N`,
`seeds = K`) arguments. Tests that need an async body or custom construction
use an ordinary `#[test]` or `#[tokio::test]`.

All constructors use the production term authority. OTP and Elixir
installations are runtime inputs selected by the constructor. Resolved code
paths and deterministic `compile_erl` outputs are cached in-process by code-path
fingerprint and source hash so repeated tests in the same binary avoid
redundant filesystem walks and compilations.

## Differential replay and live C-BEAM oracle

`replay` reads the shared TOML oracle format from `dreamvm-test-harness`. One
file describes arguments and expected values or exceptions for one function;
the caller supplies that module and function because the format does not store
them. Replay does not start C BEAM or compare the recorded OTP version with the
project's pin. Generate and review oracle data with the selected reference OTP,
then check its provenance in the project CI.

For live differential checks against the pinned canonical C BEAM, `OtpOracle`
wraps `dreamvm-test-toolchain`'s persistent loopback worker pool:

- `OtpOracle::compile_erl_fixture` compiles inline Erlang source through C
  BEAM's own `compile:forms/2` (cached by OTP version and source hash),
  producing independent reference bytecode without spawning `erlc` per test.
- `Vm::compare_with_otp` and `Vm::assert_matches_otp` execute the same module
  and arguments on DREAM and on C BEAM, comparing returned `OwnedTerm` values
  and `{class, reason}` exceptions under exact BEAM equality (`=:=`).
- `Vm::compare_with_otp_eval` compares an inline Erlang expression against the
  same canonical C-BEAM oracle.

File, TOML, and argument parsing failures return `TestVmError`. A result that
differs from the oracle panics as a test assertion. DREAM's repository xtasks
generate and verify its own oracles against the `mise.toml` pin; external
projects own the equivalent reference-data step for their fixtures.

## Errors and assertions

`TestVmError` covers runtime startup, toolchain discovery, inline source,
evaluation, call deadlines, message encoding and decoding, receive deadlines,
and stopped persistent runtimes. `TestVmError::Eval` carries the runtime's
`EvalError`; a raised exception is `EvalError::Raised { class, reason }` with
the exact reason term. Decode errors retain their `DecodeError` source, and
oracle format errors retain an `OracleParseError` source.

Use `assert_received` for the common case; it waits one second and prints the
typed failure when the assertion fails. `assert_received_within` accepts an
explicit deadline. Tests that need to inspect failures can use `receive`, which
returns `ReceiveTimeout`, `SinkStopped`, or `Decode` through `TestVmError`.
`try_receive` returns `Ok(None)` only when the sink is currently empty; a
stopped sink remains distinguishable as an error. `assert_no_message` waits a
quiet window; choose one long enough for any in-flight delivery it must rule
out.

## Ownership and layering

The crate is excluded from the production layer graph with the other test
infrastructure crates. External consumers use it as a development dependency;
it is not linked into a release artifact unless an application chooses to do
so explicitly.

`Vm` is synchronous and starts a host-runtime `Vm` for each call. `LiveVm`
owns one host-runtime `Vm` for its lifetime; dropping it stops that runtime.

The shared oracle parser comes from `dreamvm-test-harness`, which also depends
on DREAM's committed fixture crate. This keeps one oracle format, at the cost of
a larger development-dependency graph.

## Current limitations

- Only `SimVm` has virtual time. `Vm` and `LiveVm` read the real clock and
  have no freeze or advance control.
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
- There is no BEAM-visible `dreamvm_test` module. Calls to `dreamvm_test:*`
  raise `undef`, as on any VM; the facade is driven from Rust only.
- Oracle replay applies one module and function to every entry. A richer format
  belongs in the shared oracle owner, not a crate-local parser.

## Verification

The focused suite covers committed fixtures, typed decoding and resources,
oracle replay, OTP discovery, inline Erlang and Elixir, persistent message
delivery, sink termination, typed services, seed determinism, stateful typed
stubs, and in-process clusters. Toolchain-backed
tests may skip when their external prerequisite is absent; release preflight
checks those prerequisites before running required coverage.

Run:

```console
RUSTDOCFLAGS="-D warnings" cargo doc -p dreamvm-test --no-deps
cargo test -p dreamvm-test --doc
cargo test -p dreamvm-test
```

`cargo test -p dreamvm-test --doc doc_pages` compiles or runs every `rust`
block in the [Rust testing guide](../guides/testing-from-rust.md).
