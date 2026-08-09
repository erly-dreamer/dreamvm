# Multi-scheduler serving stall

## Outcome

DREAM once lost roughly one WebSocket request in tens of thousands when a
serving node ran with work stealing and more than one scheduler. The client
connected successfully, but a `gen_server:call` reply later appeared in the
server's `handle_info/2` callback instead of completing the call. Single-
scheduler runs did not reproduce the problem.

The failure was fixed by making process monitoring use the VM's authoritative
inbox directory when a target has migrated. Serving work stealing is enabled by
default, and the `+S4` saturation test is a permanent acceptance gate.

This note keeps the parts of the investigation that remain useful when changing
process routing, selective receive, aliases, work stealing, or term ownership.
The step-by-step incident log is available in git history.

## Root cause

`gen:do_call/4` creates an alias-backed monitor before sending its request. In
the failing interleaving, the target process had moved away from the scheduler
selected by the pure `home_of(pid)` calculation. The caller happened to run on
that original scheduler.

The monitor path treated `home_of(pid)` as current residence. It skipped
cross-scheduler routing, checked only the local process table, and concluded
that the live target did not exist. DREAM therefore delivered an immediate
`{'DOWN', Ref, process, Target, noproc}` to the caller.

The target was alive and the send path routed the request correctly. It later
sent the real alias-tagged reply. By then `gen:do_call/4` had consumed the bogus
`DOWN` and left its receive without the normal demonitor cleanup, so the reply
became an ordinary mailbox message and reached `handle_info/2`.

The apparent alias or selective-receive failure was therefore downstream of an
incorrect liveness decision. Reply delivery, alias conversion, mailbox order,
and receive resumption all behaved consistently with the state DREAM had
published.

## Fix

`ProcessTable::try_route_cross_sched` checks physical residency first, then
resolves one exact PID route from the generation-stamped directory. The same
observation selects the stable producer and accompanies the wake. Receiver
schedulers re-resolve it before acting, so a stale pure-home answer cannot
produce a false local liveness decision.

The monitor BIF now consumes that route before producing `noproc` when the
target is absent from the current scheduler's table. A live migrated process
receives the monitor through its exact producer; a genuinely absent directory
entry still produces the BEAM-compatible immediate `DOWN`.

This rule is narrower than “always trust a hash of the pid” and broader than a
special case for `gen_server:call`:

- `home_of(pid)` chooses an initial or preferred scheduler;
- the inbox directory records current residence;
- local tables answer only for processes physically resident there; and
- migration-sensitive routing must consult the directory before declaring a
  process dead.

## Verification

The acceptance test is
`crates/dreamvm-acceptance/tests/serving_saturation_steal_on.rs`. It starts a
serving daemon with four schedulers, drives concurrent pipelined WebSocket
clients, requires real cross-scheduler migrations, and fails on an orphaned
reply or client error. The pre-fix build reproduced the misroute; the fixed
build completed five consecutive quiet-host runs without one.

Run it with:

```console
just acceptance-fixtures
cargo build --release -p dreamvm-cli
DREAM_CLI_BIN="$HOME/dream-<worktree>-disk/release/dreamvm" \
  RUSTFLAGS="--cfg acceptance" \
  cargo test -p dreamvm-acceptance \
    --test serving_saturation_steal_on -- \
    --nocapture --test-threads=1
```

The focused guards cover the mechanisms around the bug:

- `serving_resume_frame_snapshot` proves that migration preserves a parked
  interpreter frame, registers, and resume instruction;
- `nested_receive_saveptr` proves that returning from an inner receive resets
  the scan position needed by the outer receive;
- `loom_decoupled_inbox` explores stage, wake, park, and owner-drain ordering;
- `serving_realthread_stress` drives the production migration and wake seams on
  real scheduler threads with fault injection; and
- the alias and monitor tests cover receiver-side alias conversion,
  deactivation, immediate `noproc`, and routed monitor state.

These tests are complementary. The loom and strand models establish ordering
properties, while the acceptance test retains the application-shaped monitor,
send, receive, and migration composition that exposed the defect.

## Investigation conclusions worth keeping

Several plausible causes were tested and rejected before the monitor route was
identified. Keep these conclusions in mind when a future failure has a similar
surface symptom:

- Cross-scheduler producers publish a message before posting its wake. The
  owner re-ingests and re-arms a parked receiver after migration.
- A process migration moves the owned interpreter task with its instruction
  pointer, X/Y registers, and call frames intact.
- Removing a matched message resets the selective-receive scan position, so an
  outer receive can see messages skipped by an inner receive.
- Alias-tagged sends are converted or dropped at the receiver's signal-queue
  drain. Sender-side alias activity is not the authority.
- A mailbox reply observed later by `handle_info/2` does not by itself prove a
  lost wake. Trace the monitor and alias lifecycle first; an earlier incorrect
  `DOWN` or timeout can make a correctly delivered reply stale.
- A model with a bare atomic wake bit is not faithful to DREAM's queued wake
  channel. Use the production queue shape when checking ordering with loom.

The fault-injection hooks in `dreamvm-resources` remain test-only. They widen
the migration, stage, and wake windows for real-thread tests and compile to
no-ops in ordinary builds.

## Off-heap ownership findings

The same investigation exposed a separate class of unsafe-arena defects. The
durable rule is simple:

> A `Term` stored outside one process's heap lifetime must be detached into
> off-heap storage before it enters a static, global registry, shared `Arc`, or
> cross-scheduler owner.

An atomic outer container does not make process-local children safe. Detach the
complete term graph with `OffHeapTerm::detach` or copy it into an off-heap
arena.

Confirmed violations included:

- ETS table reference terms retained by the process-independent registry;
- `system_monitor` and `system_profile` configuration;
- `cpu_topology`, `error_logger`, and `system_logger` values stored by
  `system_flag/2`; and
- static JIT boolean-term caches.

Module literals are already owned by the shared module and are not the same
case. Tests must create a genuinely process-owned boxed value at runtime; a
source literal can hide the defect by entering shared literal storage before
the test begins.

`scripts/perf-rigs/trace_config_uaf.escript` is the permanent AddressSanitizer
probe for the configuration stores. It creates boxed values in a child process,
lets that process exit, then reads and traverses every retained value.

```console
RUSTFLAGS="-Zsanitizer=address" \
  cargo +nightly build -p dreamvm-cli --bin dreamvm \
    --no-default-features --features unsafe-arena \
    --target x86_64-unknown-linux-gnu

ASAN_OPTIONS=detect_leaks=0:abort_on_error=1 \
  DREAM_OTP_ROOT=<pinned-otp-root> \
  DREAM_BIN=<asan-dreamvm> \
  <asan-dreamvm> escript scripts/perf-rigs/trace_config_uaf.escript
```

Run that probe alongside the multi-scheduler serving, ETS, large-binary, and
spawn stress cases when changing arena ownership or shared term storage.

## Remaining measurement

The monitor fix proves the `+S4` acceptance case. It does not prove every
multi-scheduler workload. The current backlog retains two distinct checks:

- re-run the Phoenix serving curve on a quiet, memory-bounded host at higher
  scheduler counts; and
- re-test the trailing `io:format` loss under migration to determine whether it
  shared this monitor-routing cause or has a separate I/O strand problem.

Current performance numbers belong in `docs/perf/status.md`; measurement
procedure belongs in `docs/perf/quiet-host-measurement.md`. This file should
remain a design and correctness note, not grow into another run diary.
