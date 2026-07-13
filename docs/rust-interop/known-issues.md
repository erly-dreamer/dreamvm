# Rust interop issue register

This is the maintainer register for confirmed Rust interoperability defects,
missing runtime mechanisms, and sharp edges. User-visible deployment limits are
summarized in [Known limitations](../known-limitations.md). Planned work belongs
in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

Delete an entry when it is fixed. Git history records the fix; this page does
not keep resolved items.

## Correctness defects

### Calling a BIF-backed module does not load its wrapper

The loader can lower a caller directly to a native `BifRef`. The callee's
`.beam` file is then never loaded, so its `-on_load` hook does not run and
`code:is_loaded/1` remains `false`. OTP loads an unloaded module before its first
call. This also means a curated NIF interception is not observed unless code
explicitly loads the wrapper.

Evidence: `tokenboard_seams.rs` and `tokenboard_observability.rs` explicitly
load `ExTokenize` and assert both the wrapper and interception state. Owner:
loader and code-server call resolution. This is an OTP parity bug and should be
fixed directly rather than deferred in the backlog.

### Fibers cannot run during the daemon's synchronous boot shim

The daemon drives boot on one thread and later moves the scheduler to its final
thread. Fiber polling is deliberately deferred until that move to preserve the
coroutine thread-pin invariant. A synchronous `-eval`, `-s`, or `-run` action
that spawns a fiber and waits for it therefore cannot complete before the serve
loop starts; a following halt can prevent the fiber from running at all.

Evidence: `Scheduler::set_defer_fiber_polls` documents the behavior and
`daemon_cmd.rs` brackets boot with that mechanism. Owner: CLI scheduler
lifecycle; tracked in the [interop backlog](../process/backlog.md#1-the-interop-buildout).

### BEAM-spawned fibers acknowledge before their body initializes

`dreamvm:spawn_native` creates, names, and links a fiber on the scheduler
thread. That same scheduler must poll the body, so the factory cannot wait for
the body's init acknowledgement without deadlocking. It returns `{ok, Pid}`
first; an immediate init failure arrives later as an exit signal. This differs
from `start_link` and from host-side `Node::spawn_process`, which can wait for
`InitFailed` or `InitTimeout`.

Evidence: `spawn_native_fiber` states the contract and discards the init-ack
receiver. Owner: host-runtime and scheduler spawn protocol; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Native gen_server teardown can lose the exit reason

When a non-trapping native gen_server's inbound channel closes, its terminate
callback receives `shutdown` even when the VM-side exit reason was different.
Trapping services receive explicit exit deliveries and do not have this loss.

Evidence: `gen_server_host::shutdown` names the missing reason sentinel. Owner:
host-runtime process teardown; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

## Missing runtime mechanisms

### `AwaitMailbox` is call-through, not native suspend-and-resume

A BIF returning `NativeOutcome::AwaitMailbox` parks the BEAM caller and later
places the matching reply in that caller's `X[0]`. The native body is not
resumed, so it cannot decode the reply, update native state, or demonitor. Use a
fiber when native code must continue after the reply.

Evidence: `dreamvm-tokenboard::config_cache` demonstrates the boundary and
`tokenboard_native_gen_call` covers the caller-facing path. Owner: the
in-scheduler native receive context in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Tier-0 NIF interception is first-party static data

`dreamvm-code-server::nif_interception::NIF_INTERCEPTIONS` is a fixed slice.
Third-party native crates cannot declare the `load_nif/2` interception needed
by their wrapper module; adding one requires editing the VM and its exact-set
test. Native MFA registration itself is independent and remains inventory
based.

Owner: code-server and assembly metadata; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### A facade-only Rust embedder cannot start a supervisor

`SupervisorSpec::start` requires `&mut Scheduler` and a Tokio runtime handle,
while `Dream` exposes a `Node`. A minimal external application can link process
homes and observe isolated exits, but it cannot ask a public Rust supervisor to
restart a `ProcessSpec` child. Applications should not reach through
`dreamvm_native::host` to obtain the scheduler.

The missing surface is a VM-scoped `Node::spawn_supervisor` plus a restartable
process-spec child factory. Evidence: the checked `process-homes` example uses
link and trap-exit lifecycle handling because no public restart path is
available. Owner: host-runtime facade and supervision.

### Embedded distribution has no reusable driver

`DreamConfig` starts local VMs. Node naming, EPMD, listeners, distribution
polling, reconnects, queue drains, and distributed shutdown remain composed in
the CLI daemon. Until that orchestration moves behind host-runtime, an
application cannot create a named embedded node or a local in-process cluster
through the SDK.

Owner: host-runtime composition; tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Embedded profiles do not boot applications

Adding OTP or Elixir code paths makes modules loadable but does not start the
application controller. APIs such as `Code.compile_string/1` that depend on the
`:elixir` application's ETS state therefore fail even though evaluator-only
Elixir code works.

Evidence: the backlog records the `application_controller` `noproc` result and
the working evaluator path. Owner: embedded boot profiles in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Callback-requested hibernation is unavailable

Native services support idle `hibernate_after`, but a callback cannot return
the OTP `hibernate` action because `erly_genserver_core::Timeout` has no matching
variant. The change belongs in erly before DREAM can expose it.

Evidence: `dreamvm-host-runtime::hibernate` documents the missing action.
Owner: `erly-genserver-core`, tracked in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Resolver-backed fiber destinations remain local-only

Fibers can send and call concrete remote pids. Destinations requiring runtime
resolution, including `{Name, Node}`, `global`, and `via`, resolve only locally.
The SDK must reuse the existing resolution contracts rather than add a second
routing path.

Owner: fiber effects and host-runtime routing in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### The fiber effect surface is incomplete

Fibers provide receive, sleep, self, send, call, multi-call, and PG monitoring.
They do not yet expose eval, standalone process monitoring, demonitoring, or
native timer verbs. Those effects require new scheduler-side desire and resume
arms; they cannot be implemented by giving the coroutine direct process access.

Evidence: `dreamvm-fiber::handle` enumerates the current effect surface. Owner:
experimental fiber runtime in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Native receive tracing is missing

`erlang:trace/3` send events work when the destination is native, but receive
events are emitted only from the interpreter's `op_remove_message`. Async,
thread, fiber, and native gen_server consumers therefore do not emit receive
trace events when they consume a delivery.

Owner: scheduler-thread native drive hooks in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### `dreamvm_native:get_state/1` has no client wrapper

OTP `sys:get_state/1` can inspect a typed native gen_server today. The planned
DREAM wrapper, which returns `'$busy'` instead of exiting on timeout, still
needs a trapping client request and timeout path. It is not part of the shipped
surface.

Evidence: the omission is enforced by the generated surface inventory. Owner:
native observability in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

## Test and runtime sharp edges

### `LiveVm::drain` is a timed delay, not a quiescence barrier

The helper sleeps for 50 ms. It does not prove that host operations, scheduler
work, and mailbox delivery are drained, so `drain` followed by `try_received`
can still race on a saturated host.

Evidence: `dreamvm-test/src/live.rs`. Owner: test support in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### Fiber parking polls every scheduler pass

A parked fiber keeps its trap published and is polled by
`resume_completed_traps` on each scheduler pass. This is correct but prevents a
fully idle VM with a sleeping fiber from parking efficiently. Event-driven
wakeup needs mailbox and timer wake sites to republish the fiber trap.

Evidence: `resume_completed_traps` and `poll_fiber_trap` in
`dreamvm-sched`. Owner: experimental fiber runtime in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### VM environments are Unicode-only

The VM environment store uses `String`. A host snapshot skips Unix entries with
non-Unicode keys or values, so child processes may receive less environment data
than a process spawned directly by the host. The stock CLI also has no empty or
explicit environment policy corresponding to `DreamConfig::beam_environment`.

Evidence: `env_store::host_snapshot_skips_non_unicode_pairs` and
`environment_config.rs`. Owner: environment boundary in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).

### DREAM-as-remsh-client is not verified

The CLI forwards `-remsh`, and OTP-client-to-DREAM-target behavior is covered.
There is no DREAM-client PTY differential, so client support must not be claimed
until that test exists. This is a verification gap, not evidence of a runtime
defect.

Owner: the existing [contingent distribution backlog
entry](../process/backlog.md#contingent--fix-on-trigger-narrowed-non-surprises-only).

### Internal logging modules use the old prefix

The internal BIF `dream_internal:emit_log_event/1` and its
`dream_log_handler` callback module predate the `dreamvm` naming convention.
Renaming them requires updating and regenerating the handler fixture together.

Owner: logging bridge cleanup in the
[interop backlog](../process/backlog.md#1-the-interop-buildout).
