# Multi-scheduler serving stall

## Outcome

DREAM once lost roughly one WebSocket request in tens of thousands when a
serving node ran with work stealing and more than one scheduler. The client
connected successfully, but a `gen_server:call` reply later appeared in the
server's `handle_info/2` callback instead of completing the call. Single-
scheduler runs did not reproduce the problem.

The failure was fixed by making process monitoring use the VM's authoritative
inbox directory when a target had moved. Production later deleted resident
movement. The current `+S4` saturation gate instead exercises fixed residency,
multi-owner runtime saturation, and the same application-shaped monitor path.
It does not observe a particular handler's admission home.

This note keeps the parts of the historical investigation that remain useful
when changing process routing, selective receive, aliases, fixed-home delivery,
or term ownership. The step-by-step incident log is available in git history.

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

The historical monitor fix consumed that route before producing `noproc` when
the target was absent from the current scheduler's table. A live resident on a
sibling scheduler received the monitor through its exact producer; a genuinely
absent directory entry still produced the BEAM-compatible immediate `DOWN`.

This rule is narrower than “always trust a hash of the pid” and broader than a
special case for `gen_server:call`:

- `home_of(pid)` chooses the fixed admission scheduler;
- the inbox directory records that exact residence;
- local tables answer only for processes physically resident there; and
- sibling routing must consult the directory before declaring a process dead.

## Verification

The current acceptance test is
`crates/dreamvm-acceptance/tests/serving_saturation_pinned.rs`. It starts a
fixed-residency serving daemon with four schedulers, drives concurrent
pipelined WebSocket clients, and fails on an orphaned reply, client error, or
stall. The former migration-count witness is historical only.

Run it with:

```console
just acceptance-fixtures
cargo build --release -p dreamvm-cli
DREAM_CLI_BIN="$HOME/dream-<worktree>-disk/release/dreamvm" \
  RUSTFLAGS="--cfg acceptance" \
  cargo test -p dreamvm-acceptance \
    --test serving_saturation_pinned -- \
    --nocapture --test-threads=1
```

The focused guards cover the mechanisms around the bug:

- `nested_receive_saveptr` proves that returning from an inner receive resets
  the scan position needed by the outer receive;
- `loom_decoupled_inbox` explores stage, wake, park, and owner-drain ordering;
- `pinned_publication_faults` drives the production stage, status, wake, and
  ingest seams on real scheduler threads with fault injection; and
- the alias and monitor tests cover receiver-side alias conversion,
  deactivation, immediate `noproc`, and routed monitor state.

These tests are complementary. The loom model and real-thread fault rows
establish ordering properties, while the acceptance test retains the
application-shaped monitor, send, and receive composition that exposed the
defect. Resident movement was later deleted from the production scheduler.

## Investigation conclusions worth keeping

Several plausible causes were tested and rejected before the monitor route was
identified. The first two rows describe the retired migration implementation;
the remaining observations still apply to current routing and receive work.

- The retired cross-scheduler producer published a message before posting its
  wake. Its destination owner re-ingested and re-armed a parked receiver after
  migration.
- The retired migration path moved the owned interpreter task with its
  instruction pointer, X/Y registers, and call frames intact.
- Removing a matched message resets the selective-receive scan position, so an
  outer receive can see messages skipped by an inner receive.
- Alias-tagged sends are converted or dropped at the receiver's signal-queue
  drain. Sender-side alias activity is not the authority.
- A mailbox reply observed later by `handle_info/2` does not by itself prove a
  lost wake. Trace the monitor and alias lifecycle first; an earlier incorrect
  `DOWN` or timeout can make a correctly delivered reply stale.
- A model with a bare atomic wake bit is not faithful to DREAM's queued wake
  channel. Use the production queue shape when checking ordering with loom.

The retained fault-injection hooks in `dreamvm-resources` are test-only. They
widen current stage and wake windows for real-thread tests and compile to
no-ops in ordinary builds. The historical migration window no longer has a
production writer.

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
- retain the historical trailing `io:format` loss as a future transfer
  regression if consuming owner-granted movement is implemented again. The
  fixed-residency runtime has no production path that can reproduce its old
  migration window.

Current performance numbers belong in `docs/perf/status.md`; measurement
procedure belongs in `docs/perf/quiet-host-measurement.md`. This file should
remain a design and correctness note, not grow into another run diary.
