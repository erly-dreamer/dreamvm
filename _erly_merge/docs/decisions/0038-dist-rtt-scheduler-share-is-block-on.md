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
`/proc/self/task/*/status`.

`/proc/self/status` is not a substitute, and not for the reason first
recorded here. `/proc/self` resolves to `/proc/<tgid>`, so it reports
the **thread-group leader** -- the main thread -- no matter which thread
reads it. It is *not* the calling thread; `/proc/thread-self/status` is.
A worker thread reading `/proc/self/status` gets main's counters, not
its own and not the process total. Verified directly: a spawned thread
that has just made 200 voluntary switches reads 200 from
`/proc/thread-self/status` and 2 -- main's count -- from
`/proc/self/status`.

That distinction changes what the correction is worth. Because
`/proc/self/status` reports main, and because both of ADR 0037's shapes
drove their work from the calling thread, which *was* main, the
instrument happened to be reading the very thread that was parking. Its
1.95 and 0.00 were real counts of a real effect. ADR 0037's error was
inferring cause from those counts, not measuring them with a broken
instrument. The `/proc/self/task/*` sum matters here because this ADR
adds shapes -- `mt_spawned`, `mt_two_tasks` -- whose work runs on a
worker, where `/proc/self/status` would have reported main's idle
count and credited them zero.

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

An earlier draft of this ADR read the netem park counts as a direct
price for a park: at 50 us, `ct_two_tasks` pays **2.13 voluntary parks
per round trip** against `mt_two_tasks`' **0.001**, and `ct_two_tasks`
is nonetheless the *faster* of the two by 0.7%, so "a park costs
approximately nothing." **That sentence is withdrawn.** The 0.001 does
not survive scrutiny.

With 50 us of enforced one-way delay, the reply has genuinely not
arrived when the reader gets there, so both ends must wait every round
trip. Tokio's multi-thread runtime has no route that waits without a
kernel-visible park: an idle worker either wins the driver `try_lock`
and blocks in `Driver::park` -- `epoll_wait` -- or blocks on a
`Condvar`, and both increment `nvcsw`
(`tokio/src/runtime/scheduler/multi_thread/park.rs`, `Inner::park`).
The only non-blocking branch is the zero-duration driver poll, which is
one pass, not somewhere a worker can sit. Roughly one park per thousand
round trips is not a thing that shape can do while idle.

What it *can* do is not be idle. The loaded-runtime experiment above
records exactly this signature -- 0.000 voluntary switches per round
trip while a CPU-bound generator keeps run queues non-empty, so workers
never reach the park path at all. If the netem runs inherited that
generator on the multi-thread side, both numbers follow: 0.001 parks
because the workers never idled, and a *slower* multi-thread result
because the dist task queued behind the load. That would make the pair
load-confounded rather than a park price. The probe was an ad-hoc
harness and is not in the tree, so the record cannot settle whether it
carried the generator; the honest statement is that the figure is
unexplained and the pair proves nothing about what a park costs.

What the netem data does support stands unchanged and is the point of
the row: at 50 us and 200 us of one-way delay the multi-thread /
current-thread gap is 0.7% and 0.2%. **Once there is wire latency,
neither the runtime flavour nor the park count is measurable against
it.** That is enough for every decision below. It is not enough to
price a park, and this ADR no longer claims to.

Separately, and independent of the netem rows: ADR 0037 inferred
causation from the correlation between its park count and its timing.
The `mt_blockon` -> `mt_spawned` pair is what refutes that inference --
same runtime, same future, 58.8% faster, parks gone. The park count was
a symptom of the `block_on` shape. What `block_on` costs is the
cross-thread handoff.

## Decision

**ADR 0037's decision stands: no `io_uring` socket backend.** ADR 0037
declined it on a decomposition this ADR has just taken apart, so the
decline is re-derived from scratch. The load-bearing argument is the
size of what a socket backend can address, and it is a factor of four
below dreamvm ADR 0009's bar.

**What `io_uring` actually removes is syscall entry and exit.** Not the
codec, not the kernel's work moving the bytes -- skb allocation, the
copy, TCP state, waking the peer's reader are all still there and the
ring does not touch them. Not the async machinery either: a completion
still wakes a task through the same futures, waker and readiness layer
an epoll readiness event does.

Entry and exit is measurable, and now measured rather than estimated.
On the reference host a forced `getpid(2)` -- the cheapest syscall
there is, so what it times is the transition and nothing else -- costs
**45 ns**, best of five runs of two million each. Two per round trip is
**~91 ns**, which against the 5.2-5.8 us production-shape round trip is
**1.6-1.8%**. An order of magnitude below the >=20% bar, and well under
the "under 5%" this ADR previously asserted without a number. The
achievable saving is smaller still: without `IORING_SETUP_SQPOLL` the
ring costs an `io_uring_enter` of its own, so it trades syscalls rather
than removing them. And `SQPOLL`, the one mode that would genuinely
remove the submission syscall, does it by busy-polling the ring inline,
which the pool-tier idle-CPU budget in
`docs/stewardship/performance-bar.md` independently forecloses.

Two qualifications on that 45 ns. This host reports `meltdown: Not
affected` and runs no page-table isolation; `spectre_v2` is mitigated
by enhanced IBRS. A PTI host pays several times more per syscall -- but
so does every *other* syscall on the path (each end's send and recv,
`epoll_wait`, the futex wake), so the round trip the ratio divides into
moves with it and the share does not scale linearly. Re-measuring the
margin on such a host means re-measuring the round trip there too. The
figure above bounds the reference host, which is the host every other
number in this ADR came from.

**And independently, neither available route preserves the transport
seam today.** `tokio-uring`'s `TcpStream` does not implement
`tokio::io::AsyncRead` / `AsyncWrite`, and the low-level `io-uring`
bindings put every `unsafe` block in a workspace that is
`#![forbid(unsafe_code)]` while `AsyncAdapter::poll` is documented as
droppable mid-read. Both fail ADR 0009's same-public-API requirement.
This leg is real but contingent -- it is a fact about the 2026 crate
ecosystem and about a workspace policy an ADR could scope an exception
to. The margin is not contingent on either. Lead with the margin.

**Do not quote 19-21% as the io_uring margin.** The gap between
`transport_floor/blocking_tcp` (1.82 us) and
`transport_floor/tokio_tcp` (2.92 us) is ~1.1 us, which against a
5.2-5.8 us round trip is 19-21% and straddles the bar. It is a real
number and it is the widest defensible reading of "what async sockets
cost" -- but it is futures machinery, waker bookkeeping, readiness
caching and `poll_read` / `poll_write` indirection, every bit of which
an `io_uring` backend keeps. It is the cost of a different change than
the one being declined.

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
place, so the lever was open. It has nothing to recover: in the shape
that matters, `mt_two_tasks` on loopback, there are **0.000 parks per
round trip** to elide. Spinning trades idle CPU for a term that is
already absent, whatever a park costs. This does not depend on the
withdrawn netem park price -- that pair was offered as a second leg and
is now gone; the loopback park count was always the argument.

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
- **The netem park counts are unexplained and want re-measurement.** The
  `mt_two_tasks` row's 0.001 parks per round trip is not a shape the
  multi-thread runtime can produce while idle, and the leading
  explanation -- that the run inherited the preceding experiment's
  CPU-bound load generator -- would make the row load-confounded. The
  probe was an ad-hoc harness and is not in the tree, so the record
  cannot settle it. A re-run needs the park counter and the load state
  recorded together, per row, and the harness committed. The timing
  columns are unaffected: the 0.7% and 0.2% deltas are paired ratios
  measured the same way as every other pair here.
- Provenance discipline, the second methodological lesson after
  `block_on` placement. Both a wrong instrument sentence and a load
  state that may or may not have carried between experiments survived
  into an accepted ADR because neither was recorded per row. Any future
  runtime measurement in this workspace states, per row: driver
  placement, load state, and which thread the counter was read from.
