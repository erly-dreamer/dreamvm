# 0038: The dist RTT scheduler share is `block_on` placement

Status: Accepted
Date: 2026-07-31

Amends ADR 0037. Its decision holds; its decomposition does not.

Closes the `erly-erldist-tokio-local` item as measured-and-declined.

## Context

ADR 0037 declined an `io_uring` socket backend on the finding that the
residual small-message dist round trip is dominated by tokio
multi-thread scheduler parks: of a 12.5 us round trip, ~1.65 us codec,
~1.9 us kernel, and **~58% two thread parks** -- 1.95 voluntary context
switches per round trip under the multi-thread runtime against 0.00
under current-thread, on byte-identical work over the same socket.
Varying `worker_threads` across 1, 2 and 24 moved nothing, which the ADR
read as "the multi-thread park path itself, not cross-core handoff."

It named two limits it had not tested. The runtime was otherwise idle,
so every wake found a parked worker; under load a woken task might come
off a run queue without a thread wakeup. And both ends lived in one
process on loopback, so there was no NIC, no interrupt and no wire
latency. It also promoted the deferred current-thread sibling
`erly-erldist-tokio-local` from an ergonomic item to one with "a
measured payoff," and made itself that crate's forcing function.

This ADR is the follow-up that tested those two limits. Both are real
and both shrink the effect. But the dominant term turned out to be a
third thing ADR 0037 did not consider, and it is a property of the
benchmark harness rather than of the runtime.

## What was measured

A paired probe over the same `DistConnection<TcpStream>` ping-pong
(`DistMessage::Send` of one atom, 35 bytes on the wire steady-state),
varying only *where the driving future runs*. Absolute point estimates
on this host move 12-49% run to run on identical binaries, exactly as
ADR 0037 recorded, so every conclusion below rests on the paired
per-repetition ratio, never on an absolute delta. Voluntary context
switches are summed across **every** thread in the process, via
`/proc/self/task/*/status`; reading `/proc/self/status` reports the
calling thread only, which credits zero switches to any shape whose work
runs on a worker.

Six repetitions, 40 000 round trips each, release build, loopback,
24 worker threads, otherwise-idle host:

| shape                                        | mean us | vol ctx/RTT |
|----------------------------------------------|---------|-------------|
| `mt_blockon` -- multi-thread, `Runtime::block_on` | 13.64 | 1.93 |
| `ct_blockon` -- current-thread, `block_on`   | 4.71    | 0.00        |
| `mt_spawned` -- multi-thread, same future spawned | 5.57 | 0.00 |
| `mt_two_tasks` -- multi-thread, one task per end | 5.57 | 0.00 |
| `ct_two_tasks` -- current-thread, one task per end | 4.98 | 0.00 |

`mt_blockon` is ADR 0037's `dist_rtt/tcp`; `ct_blockon` is its
`dist_rtt/tcp_current_thread`. The pair reproduces: **65.1%** mean
improvement (63.3 / 70.8 / 64.1 / 61.2 / 64.8 / 66.6), comfortably
containing ADR 0037's 54-63% band.

The new row is `mt_spawned`. It runs the **identical future** on the
**identical multi-thread runtime**; the only difference is
`tokio::spawn` instead of `Runtime::block_on`. It is **58.8%** faster
(54.7 / 65.3 / 60.0 / 54.3 / 60.6 / 57.9), and its context-switch count
falls from 1.93 per round trip to 0.000.

So essentially the whole of ADR 0037's "58% multi-thread scheduler
parks" is the `block_on` placement. Once the driver is a spawned task,
the multi-thread runtime is within **10.4%** of current-thread
(`mt_two_tasks` against `ct_two_tasks`: 0.5 / 9.5 / 17.1 / 16.3 / 16.3
/ 2.5), and the parks are simply gone.

### The mechanism

`Runtime::block_on` on a multi-thread runtime polls the future on the
**calling** thread, which is not a worker and never owns the I/O driver.
Every readiness event therefore has to cross threads: a worker blocks in
`epoll_wait`, wakes, and futex-wakes the blocked `block_on` thread. Two
blocking waits per round trip, which is the 1.95 the ADR counted. A
spawned task runs on a worker that can poll the I/O driver itself, so
the readiness event and the task that wants it are on the same thread
and nothing blocks.

ADR 0037's own worker-count sweep is the tell, read the other way. The
number did not move across 1, 2 and 24 workers because the `block_on`
thread is not a worker at any of those counts. Re-running the sweep with
the spawned shape included confirms it -- `mt_blockon` -> `mt_spawned`
is 53.9% / 53.3% / 55.0% / 58.8% at 1 / 2 / 4 / 24 workers, and
`mt_blockon` parks ~1.98 times per round trip at every one of them.

### The two limits ADR 0037 named

**Loaded runtime.** Background load of 24 tasks alternating a burst of
arithmetic with `yield_now`, so run queues stay non-empty and the load
itself contributes no voluntary context switches. At an equal OS-thread
budget -- 24 loaded workers driving the dist tasks, against 23 loaded
workers plus one dedicated current-thread runtime on its own thread --
the dedicated runtime wins 39.7% (49.1 / 32.5 / 29.3 / 33.8 / 48.9 /
44.6). But both shapes record 0.000 voluntary switches per round trip.
That is queueing behind CPU-bound work, not a park: the dist task waits
its turn on a busy run queue. Isolating latency-sensitive I/O from
CPU-bound load is a real and useful effect, and it is not the effect
ADR 0037 described.

**Non-loopback path.** Two hosts were not available. Two substitutes,
both in an unprivileged user + network namespace:

- A **veth pair** with routes forcing traffic across the virtual device
  rather than `lo`, so the packets traverse a real network driver and
  softirq path. `mt_two_tasks` 5.33 us against `ct_two_tasks` 4.36 us:
  18.1% (15.0 / 22.6 / 20.9 / 15.4 / 16.7), a tighter band than
  loopback and the same order of magnitude.
- **netem-delayed loopback** at 50 us and 200 us one-way, which is the
  first configuration where the reply genuinely has not arrived when the
  reader gets there. `mt_two_tasks` against `ct_two_tasks` is **0.7%**
  at 50 us and **0.2%** at 200 us. The runtime flavour stops mattering
  the moment a wire is involved.

netem also prices a park directly, and the price is the finding. At
50 us, `ct_two_tasks` pays **2.13 voluntary parks per round trip** and
`mt_two_tasks` pays **0.001** -- and `ct_two_tasks` is the *faster* of
the two, by 0.7%. A park costs approximately nothing. ADR 0037 inferred
causation from the correlation between its park count and its timing;
the park count was a symptom of the `block_on` shape, not the price of
it. What `block_on` actually costs is the cross-thread handoff.

## Decision

**ADR 0037's decision stands: no `io_uring` socket backend.** The
reasoning that carries it is the part that never depended on the
decomposition. `tokio-uring`'s `TcpStream` does not implement
`tokio::io::AsyncRead` / `AsyncWrite`, and the low-level `io-uring`
bindings put every `unsafe` block in a workspace that is
`#![forbid(unsafe_code)]` while `AsyncAdapter::poll` is documented as
droppable mid-read. Both routes still fail dreamvm ADR 0009's
same-public-API requirement.

The margin argument needs restating carefully, because the baseline it
divides into moved by more than a factor of two and ADR 0037's "under
10% of the round trip" no longer follows from anything.

Take the widest defensible reading first. The gap between
`transport_floor/blocking_tcp` (1.82 us) and
`transport_floor/tokio_tcp` (2.92 us) is ~1.1 us of async-socket
machinery over raw blocking syscalls. Against a 5.2-5.8 us
production-shape round trip that is **19-21%** -- straddling ADR 0009's
>=20% bar rather than sitting comfortably under it. Anyone quoting a
margin should quote that one, not ADR 0037's.

But that 1.1 us is not what a socket backend addresses. It is futures
machinery, waker bookkeeping, readiness caching and `poll_read` /
`poll_write` indirection, and an `io_uring` backend keeps all of it --
a completion still has to wake a task through the same layer. What
`io_uring` removes is *syscall entry and exit*, which is a fraction of
even the 1.82 us blocking floor; most of that floor is kernel work the
ring does not touch (skb allocation, the copy, TCP state, waking the
peer's blocked reader). Two syscalls per round trip at entry/exit cost
is a few hundred nanoseconds -- **under 5%**. The one mode that would
do better, `IORING_SETUP_SQPOLL`, removes the submission syscall by
busy-polling the ring inline, which the pool-tier idle-CPU budget in
`docs/stewardship/performance-bar.md` independently forecloses.

So the honest position is: the *measured* margin is no longer a
comfortable decline, and the *mechanistic* margin is well under the
bar. A future reader re-opening this should not lean on either. Attack
the implementation-route argument instead -- it is the load-bearing
one, it is independent of any host, and nothing in this ADR weakened
it.

**No `erly-erldist-tokio-local`, on performance grounds.** ADR 0037
made itself that crate's forcing function on a measured ~58% payoff.
The payoff is ~10% on loopback, ~18% over a veth, and ~0% once there is
wire latency. That does not buy a crate. Two further facts settle it:

- A caller does not need a new crate to use a current-thread runtime.
  `DistConnection<S>` requires `S: Send`, not a `Send` *future*, and
  every current-thread measurement above drives the shipped
  `DistConnection<TcpStream>` on a `Builder::new_current_thread()`
  runtime unchanged. The deployment shape the crate was supposed to
  enable already works.
- What `LocalAsyncAdapter` actually buys is the ability to hold a
  non-`Send` stream or to compose with non-`Send` caller state -- an
  API-reach question for thread-per-core runtimes, not a latency one.
  The trait stays in `erly-erldist` for whenever a caller with that
  shape turns up. Building the crate is then justified by the caller,
  and the scope doc's Out-of-scope entry says so instead of citing a
  number that does not hold.

**No bounded spin-before-park.** `performance-bar.md`'s pool-tier
idle-CPU rule now permits bounded spin-then-park where it earns its
place, so the lever was open. It has nothing to recover: the netem
measurement prices a park at approximately zero, and in the shape that
matters (`mt_two_tasks`) there are 0.000 parks per round trip to elide.
Spinning would trade idle CPU for a term that is already absent.

**The crate's guidance changes, and it is worth more than the crate
would have been.** `erly-erldist-tokio`'s scope doc previously told
callers the lever was the runtime flavour. The lever is the *placement*:
drive the connection from a spawned task, never from `Runtime::block_on`
on a multi-thread runtime. That is worth 59% on this workload, needs no
new crate, no feature gate and no dependency, and a consumer reading the
crate today has no way to discover it.

## Consequences

- `benches/dist_rtt.rs` gains `tcp_spawned` and `tcp_two_tasks`, and
  relabels `tcp` as the `block_on` anti-pattern it measures rather than
  "the workload of record." The pair to read is now `tcp_two_tasks`
  against `tcp_current_thread_two_tasks`; the pair to read as a warning
  is `tcp` against `tcp_spawned`.
- `docs/crates/erly-erldist-tokio.md`'s Performance budget and Runtime
  stance carry the corrected numbers and the placement guidance. The
  budget's multi-thread figure tightens from "under 15 us" to "under
  8 us for a spawned driver," because the 15 us was sized around the
  `block_on` shape.
- `erly-erldist-tokio-local` moves from an anticipated sibling with a
  measured payoff to an Out-of-scope entry deferred on caller demand for
  a non-`Send` stream. `LocalAsyncAdapter` stays where it is.
- The methodological lesson is worth more than either number. Both ADRs
  measured the same code and disagreed by a factor of six, because
  ADR 0037 measured through `Runtime::block_on` -- the natural thing to
  reach for in a Criterion benchmark, and a shape no production caller
  has. When a benchmark and a deployment differ in where the future
  runs, they are not measuring the same system. Any future runtime-level
  measurement in this workspace states its driver placement, and
  measures the spawned shape, before drawing a conclusion about the
  scheduler.
- Reopening the `io_uring` item still needs new evidence, and the shape
  of that evidence is unchanged from ADR 0037: a workload where codec
  and scheduler shares are small and the syscall share is large. Bulk
  transfer of large frames remains the plausible candidate.
- The measurement is reproducible with `cargo bench -p
  erly-erldist-tokio`. The paired ratios are the durable numbers; the
  absolute figures are host-specific and noisy.
- Limits of *this* evidence, stated so the next reader can attack it the
  way this ADR attacked ADR 0037. There are still no two hosts: veth and
  netem exercise a driver and a delay but share a kernel, a page cache
  and a clock. The load generator is CPU-bound and uniform, so it models
  a saturated compute tier, not a runtime whose tasks are themselves
  I/O-blocked. And the peer is our own `DistConnection`, not a BEAM
  node; a real OTP peer's `dist_util` loop has its own wake latency that
  none of these shapes include.
