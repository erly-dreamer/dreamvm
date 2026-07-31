# 0037: The dist RTT residual is runtime scheduling, not syscalls

Status: Accepted (amended by ADR 0038 for the decomposition)
Date: 2026-07-31

Closes the `io_uring` socket backend item for `erly-erldist-tokio`.

> **Amended by ADR 0038.** The decision below stands; the decomposition
> that motivated it does not. The ~58% attributed here to "two tokio
> multi-thread scheduler parks" is the cost of driving the connection
> from `Runtime::block_on` on a multi-thread runtime, which polls the
> future on the calling thread -- not a worker, and never the owner of
> the I/O driver. The same future `tokio::spawn`ed on the same runtime
> is 58.8% faster and records zero parks. Read this ADR for why the
> `io_uring` backend was declined, which ADR 0038 re-derives and
> upholds; read ADR 0038 for what the round trip is actually made of,
> for the loaded-runtime and non-loopback cases this ADR left untested,
> and for the withdrawal of the `erly-erldist-tokio-local` forcing
> function below.

## Context

dreamvm's perf experiments put small-message distribution round-trip
latency at roughly 1.15-1.46x C-BEAM and attributed the residual to
per-round-trip *syscall and async-task-wakeup overhead* rather than CPU
work. The proposed remedy was an `io_uring` socket backend behind a
Linux-only, default-off Cargo feature: collapse the read+write syscall
pair per round trip via submission queues. The dreamvm workspace's ADR
0009 (feature-gated unsafe performance paths) governs that shape and
sets a **>=20% improvement criterion** on a representative workload
before such a path may ship.

The attribution had never been decomposed. "Syscall + wakeup" names two
mechanisms with very different remedies, and only one of them is a
socket-backend problem. So the first work was a benchmark that
separates them, not a backend.

`crates/erly-erldist-tokio/benches/dist_rtt.rs` times a real
`DistConnection` ping-pong (`DistMessage::Send` of a single atom, 35
bytes on the wire steady-state) and prices each layer beneath it:

- `dist_rtt/duplex` -- the same ping-pong over `tokio::io::duplex`. No
  socket, no syscall, no reactor: the codec and state-machine floor.
- `transport_floor/blocking_tcp` -- the same bytes over blocking
  `std::net`. The irreducible kernel cost, no async machinery at all.
- `transport_floor/tokio_tcp` / `tokio_tcp_tasked` -- the same bytes
  over tokio, without and with a genuine park/unpark per direction.
- `dist_rtt/tcp` / `dist_rtt/tcp_current_thread` -- the full dist round
  trip over loopback TCP, byte-identical work, differing only in which
  tokio scheduler delivers the read completion.

### What the measurement says

Eight repetitions, one fresh process each, release build, x86_64 Linux
6.x, 24 cores, otherwise-idle host:

| measurement                        | mean    | min     |
|------------------------------------|---------|---------|
| `dist_rtt/duplex`                  | 1.65 us | 1.53 us |
| `transport_floor/blocking_tcp`     | 1.93 us | 1.78 us |
| `transport_floor/tokio_tcp`        | 2.94 us | 2.65 us |
| `transport_floor/tokio_tcp_tasked` | 8.61 us | 7.22 us |
| `dist_rtt/tcp_current_thread`      | 5.17 us | 4.81 us |
| `dist_rtt/tcp`                     | 12.52 us| 11.29 us|

Absolute point estimates on this host move 12-49% run to run across
identical binaries, so absolute deltas are close to worthless. The
*paired* per-repetition comparison is stable: `tcp_current_thread`
beats `tcp` by **54.4% / 59.5% / 57.4% / 58.0% / 57.1% / 63.3% / 59.0%
/ 60.8%** -- a 54-63% band on an effect of ~58 points, against a
per-benchmark noise floor of roughly 4-6% in the well-behaved
repetitions.

A separate instrumented run counted kernel-visible parks directly, via
`voluntary_ctxt_switches` in `/proc/self/status` over 100 000 round
trips:

| shape                                | us/RTT | voluntary ctx switches/RTT |
|--------------------------------------|--------|----------------------------|
| dist over TCP, multi-thread runtime  | 11.4   | 1.95                       |
| dist over TCP, current-thread runtime| 4.68   | 0.00                       |
| dist over duplex, either runtime     | ~1.5   | 0.00                       |

Two thread parks per round trip under the multi-thread runtime; none
under the current-thread runtime, for byte-identical work over the same
socket. Varying `worker_threads` across 1, 2 and 24 moved nothing
(11.05 / 10.93 / 11.39 us, ~1.95 parks throughout), so this is the
multi-thread scheduler's park path itself, not cross-core handoff cost.

> **Withdrawn by ADR 0038.** The counts are real -- the same sweep with
> `mt_spawned` added reproduces them -- but they read the other way. The
> number does not move across 1, 2 and 24 workers because the `block_on`
> thread is not a worker at any of those counts.

### What that means for a socket backend

Of a 12.5 us multi-thread round trip: ~1.6 us is codec and state
machine, ~1.9 us is the kernel moving the bytes, and ~7.3 us -- **about
58%** -- is the two thread parks that the current-thread runtime does
not pay.

A socket backend cannot touch the codec floor and cannot touch the
kernel floor. It could shave syscall entry, which is a fraction of the
~1 us between `blocking_tcp` and `tokio_tcp`. It cannot touch the
scheduler share at all: an `io_uring` completion is delivered to a
parked tokio task through exactly the same wake path an epoll readiness
event is. The one `io_uring` mode that would bypass that path is inline
busy-polling of the ring (`IORING_SETUP_SQPOLL` or an equivalent spin),
and that is foreclosed independently by the pool-tier idle-CPU budget
in `docs/stewardship/performance-bar.md`, which requires ~zero idle CPU
draw on a Raspberry Pi-class deployment.

So the >=20% criterion is not merely unmet -- the addressable share is
under 10% of the round trip before any implementation detail is
considered.

### What building it would have cost

Independent of the measurement, the two available routes are both bad:

- **`tokio-uring`.** Its `TcpStream` does not implement
  `tokio::io::AsyncRead` / `AsyncWrite`; it uses an ownership-passing
  `BufResult<usize, T>` API precisely because `io_uring` requires the
  buffer to stay valid until the completion arrives. So it cannot slot
  in as an `S` in `DistConnection<S>` without an owned-buffer shim that
  reintroduces a copy. It also requires its own `tokio_uring::start`
  runtime rather than the caller's. Last release 0.5.0, May 2024; the
  README still describes the project as "still very young".
- **`io-uring`** (the low-level bindings, actively maintained, 0.7.13
  as of June 2026) puts every `unsafe` block in *our* crate. The
  soundness burden is not incidental: `AsyncAdapter::poll` is
  documented as droppable mid-read, and dropping a future with an
  in-flight `IORING_OP_RECV` means the kernel may later write into
  freed memory. Handling that correctly needs owned buffers with a
  cancellation graveyard -- which is the ownership-passing API
  `tokio-uring` exposes, and which is why it cannot be `AsyncRead`.

Both routes therefore also fail ADR 0009's item 3: identical public API
on both paths. A backend that forces the transport seam to change shape
is not a feature-gated implementation swap.

## Decision

**No `io_uring` socket backend for `erly-erldist-tokio`.** The residual
small-message RTT is dominated by tokio multi-thread scheduler parks,
which a socket backend does not address; the addressable share is below
the ADR 0009 bar by a wide margin; and neither available implementation
route preserves the `AsyncRead + AsyncWrite` transport seam that the
crate's pluggable-transport shape rests on.

The lever that *does* move this workload is the runtime flavour driving
the connection, and it is portable: no `unsafe`, no feature gate, no
Linux-only code, no new dependency. That makes the deferred
current-thread sibling named in the crate's Runtime stance
(`erly-erldist-tokio-local`) the item with the measured payoff, and
this ADR is its forcing function.

> **Withdrawn by ADR 0038.** The lever is the driver *placement*, not
> the runtime flavour: spawn the task, never `Runtime::block_on` on a
> multi-thread runtime. `erly-erldist-tokio-local` is declined on
> performance grounds and needs no forcing function; the payoff is ~10%
> on loopback and ~0% once there is wire latency. The `io_uring` decline
> above is unaffected -- ADR 0038 re-derives it, on a measured 1.6-1.8%
> syscall share rather than on this ADR's decomposition.

The workspace stays `#![forbid(unsafe_code)]` here. Nothing in this ADR
weakens dreamvm ADR 0009; it records that this particular applicant does
not clear the gate the ADR set.

## Consequences

- `erly-erldist-tokio` ships a Criterion suite. Its Performance budget
  moves from "deferred per ADR 0015, no representative caller workload
  identified" to a measured decomposition with numbers. The ADR 0015
  deferral was honest when written and is now discharged: dreamvm is
  the caller workload and the RTT is the number.
- The backlog item is closed as measured-and-declined rather than left
  open. Reopening it needs new evidence, and the benchmark says what
  that evidence would have to look like: a workload where the codec and
  scheduler shares are small and the syscall share is large. Bulk
  transfer of large frames is the plausible candidate -- it is not this
  workload, and it was not what the RTT residual was about.
- The measurement is reproducible: `cargo bench -p erly-erldist-tokio`.
  The paired `tcp` / `tcp_current_thread` comparison is the durable
  number; the absolute figures are host-specific and noisy.
- Limits of the evidence, stated so a later reader can attack them
  properly. The runtime is otherwise idle, so every wake finds a parked
  worker; under real load a woken task may come off a run queue without
  a thread wakeup, which would shrink the scheduler share. Both ends of
  the connection live in one process on loopback, so there is no NIC,
  no interrupt and no wire latency -- which flatters the syscall share,
  i.e. errs in favour of the backend that was declined. The loaded-
  runtime case is not measured.
- `transport_floor/tokio_tcp` deliberately reads into an exactly-sized
  buffer and, in that shape, completes without parking at all (0.000
  context switches per round trip) because tokio's cached readiness
  lets the next read be attempted eagerly. That is an artefact of
  driving both ends from one task and is *not* a production shape; it
  is kept as the optimistic async floor, with `tokio_tcp_tasked` beside
  it as the realistic one. Do not read `tokio_tcp` as an achievable
  target.
