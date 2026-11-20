# Testing experience

Status: design search with implementation landing incrementally. Pillars 1
(hermetic in-process clusters) and 2 (connection- and frame-level fault
injection) are available through `dreamvm_test::TestCluster`. Pillar 3 (virtual
time) is available only as the seed-deterministic `dreamvm_test::SimVm`; the
live-VM clock verbs and the BEAM-facing `dreamvm_test` / `DreamVM.Test.Clock`
veneer were retired with the runtime that hosted them (see the pillar 3 status
note below). Pillars 4
through 11 remain design-only; except where a pillar records landed work,
nothing here is committed API. This document maps the space of testing
capabilities DREAM can offer that the BEAM ecosystem cannot, ranks them, and
names the seams each one needs. Implementation increments should be dispatched
from the sequencing section at the end.

## The bar

DREAM owns its scheduler, ProcessState, resident Store, timer wheel, mailboxes, code loading,
term codec, and distribution transport in safe Rust, and can run many VMs in
one OS process. Those are exactly the levers a test harness wants and exactly
what OTP's C internals never expose. The bar for everything below: it must be
meaningfully better than what ExUnit, common_test, PropEr/StreamData, meck/Mox,
`peer`, or Concuerror already do, not a rewrite of them with a `dreamvm`
prefix. When an idea reduces to "the BEAM one, but ours," drop it.

The audience is two-sided and the experience must feel native on both:

- `dreamvm-test`, the Rust crate (exists; owns the oracle/differential
  helpers today).
- `dreamvm_test`, the Erlang-visible module, per the naming law.
- `DreamVM.Test`, the Elixir namespace, integrating with ExUnit idiom
  (`use DreamVM.Test.Cluster`, tags, async-safe).

One substrate, three doors. The BEAM-facing modules are thin verbs over the
same scheduler-owned effects the Rust API uses; there is never a second
implementation behind the Erlang names. How that BEAM-facing door is built
(the `dreamvm_test` dispatch primitive, its capability-gated presence, and
which pillar to veneer first) is proposed in
[beam-test-veneer.md](beam-test-veneer.md).

## Safety posture

The test surface is capability-gated at VM construction. A production VM boots
without it: the `dreamvm_test` module is absent, the Rust hooks return a typed
capability error, and pure-BEAM code cannot observe that the surface exists.
This follows the trust-model rule that capabilities are explicit at
construction, never inferred from VM state. A stray RPC must never be able to
partition a production cluster.

All inspection and injection goes through scheduler-owned effects. No test
API reads process state off-thread or mutates a mailbox behind the owner's
back; assertions observe at slot boundaries where state is coherent.

## Pillars

### 1. Hermetic in-process clusters

Status quo: multi-node BEAM tests use `peer`/`ct_master`, real OS processes,
EPMD and port juggling, seconds of startup, flake under parallelism, teardown
leaks. Most teams simply do not write multi-node tests.

DREAM: `LocalClusterConfig` already boots a startup-verified in-process full
mesh with independent VM state. The testing layer wraps it per-test:
five nodes in milliseconds, automatic teardown, no ports shared with a
sibling test, `async: true` safe because every test owns its own VMs.

```elixir
use DreamVM.Test.Cluster, nodes: [:a, :b, :c, :d, :e]

test "pg converges after heal", %{cluster: c} do
  Cluster.partition(c, [:a, :b], [:c, :d, :e])
  # ... make conflicting joins on both sides ...
  Cluster.heal(c)
  Cluster.await_quiescence(c)
  assert Cluster.on(c, :a, fn -> :pg.get_members(:g) end) ==
         Cluster.on(c, :e, fn -> :pg.get_members(:g) end)
end
```

```rust
let c = TestCluster::start(["a", "b", "c"]).await?;
c.partition(&["a"], &["b", "c"]).await?;
```

Needs: per-test wrapper over `LocalClusterConfig`, member kill/restart with
stable identity (tests takeover locally), and eventually the in-memory
transport from pillar 2 so nothing touches real TCP. Kill/restart of a member
is also the missing primitive for failover tests nobody writes today.

#### Status: Rust wrapper landed (increment 1)

The Rust-facing `dreamvm_test::TestCluster` wraps `LocalCluster`:

- `TestCluster::start(["a", "b", "c"]).await` boots the startup-verified full
  mesh (bare names resolve to `<name>@127.0.0.1`); `TestCluster::config()` sets
  a cookie, per-member `VmConfig`, or the capability flag.
- `kill(node)` / `restart(node)` are the failover primitive. Kill is a
  deterministic graceful member stop (peers observe an ordinary `nodedown`, the
  node name is released); restart re-boots from the member's declared `VmConfig`
  under the same node name (local takeover) and waits for the mesh to reconverge
  before returning. These landed on `LocalCluster` itself
  (`kill`/`kill_blocking`, `restart`/`restart_blocking`), since the shared EPMD
  lease, Tokio handle, per-member config, and the `pub(crate)` distribution
  control lane all live there; `TestCluster` adds the capability gate and the
  ergonomics.
- `on(node, |handle| async { ... })` runs a closure against a member's
  host-runtime `Node` handle and returns its result. Every effect crosses the
  scheduler-owned host-op/query channels, so there is no torn read.
- Teardown is automatic: `TestCluster` holds a `LocalCluster`, whose `Drop`
  aborts every VM and releases the shared EPMD lease. Each cluster owns its own
  VMs and a private EPMD lease on an OS-assigned loopback port, so `async: true`
  tests never share ports.

Capability judgment (recorded here per the workspace's genuine-ambiguity rule):
the safety posture wants the capability decided at VM construction and never
inferred from live VM state. In this increment the test surface *is* the
`TestCluster`, so the capability is a token minted at `TestCluster`
construction and checked on every hook; a `test_capability(false)` cluster
returns a typed `CapabilityRequired` from `on`/`kill`/`restart`, giving a real
negative path. Pure-BEAM code cannot observe the surface because the
BEAM-visible `dreamvm_test` module does not exist yet. When that veneer lands
(last, per the sequencing rule) the capability graduates to a genuine
VM-construction flag so the module can be absent on a production VM. Threading a
capability flag through `dreamvm-native`'s production `VmConfig` now would add
test-only surface to the production boot path for no reachable consumer.

Dogfood: `crates/dreamvm-test/tests/test_cluster.rs` re-expresses the
`partition_heal` acceptance scenario over `TestCluster`: full mesh, kill a
member (survivors observe it leave), restart it (survivors observe it rejoin
under the same identity), with none of the raw-`DreamNode` listener/accept/poll
ceremony. A blocking twin lives in
`crates/dreamvm-node/tests/local_cluster_embed.rs`.

Not yet in this increment: the in-memory transport and link-level fault
injection (pillar 2), TLS members (a `DreamNode` capability the `LocalCluster`
facade does not expose), and the BEAM-facing `dreamvm_test`/`DreamVM.Test`
veneer (lands last).

### 2. Distribution fault injection and wire taps

Status quo: toxiproxy or iptables scripts outside the runner; nothing
BEAM-native; wire-level corruption tests essentially do not exist outside VM
implementers' own suites.

DREAM owns every peer connection, so a per-link policy hook can drop, delay,
duplicate, reorder, corrupt, or sever traffic, and a tap can record frames
with decoded ETF (`dreamvm dist-tap`, tcpdump for distribution). The same
hook is the MITM seam for security testing and the record/replay seam for
debugging.

```erlang
dreamvm_test:net(drop, NodeA, NodeB, 0.05),        %% 5% loss
dreamvm_test:net(delay, NodeA, NodeB, {30, ms}),
dreamvm_test:partition([A, B], [C]),
dreamvm_test:heal().
```

Needs: the transport trait / per-link policy hook in the distribution layer.
This is the same seam the API contract review should reserve for pluggable
transports (TLS, mTLS, in-memory), so design them together. Dogfood
immediately: our own `partition_heal` and `global_converge` acceptance tests
become first consumers.

#### Design (recorded before wiring): three altitudes, two of them cross-cutting

The transport is a *closed enum* today: `dreamvm_distribution::DistTransport`
(`Plain` / `Tls`), publicly re-exported from `dreamvm-distribution`. The raw
socket lives one layer down in erly's `erly-erldist-tokio` /
`erly-erldist-tls-tokio`, hard-wired to a concrete `tokio::net::TcpStream` /
`TlsStream<TcpStream>`. erly's post-handshake `Connection` and `Handshake` are
sans-IO (bytes in, events/bytes out), but the actual socket read/write is
inlined in erly's tokio adapter. There is no transport *trait* anywhere yet, and
the landed contract review (`docs/process/rust-interop-known-issues.md`)
does not reserve one. This seam is greenfield.

The fault verbs split by the altitude they need, which maps directly onto
whether they touch production public API:

- **Connection-level partition / heal / sever (this increment, fully
  test-gated, zero production-transport or erly change).** OTP and iptables
  model a partition as *the link goes away*; `partition_heal` itself proves it
  by disconnecting one side and observing `nodedown`, then redialling and
  observing `nodeup`. DREAM already owns those primitives:
  `DreamNode::disconnect_and_fanout` closes a link and fanouts `nodedown`; the
  peer detects the close on its next drive and fanouts its own `nodedown`;
  `DreamNode::connect` redials and both ends see `nodeup`. `LocalCluster`
  orchestrates them over the existing distribution-control lane (the previously
  `#[cfg(test)]` `Disconnect` request is promoted to always-compiled), tracking
  the set of severed links so `heal` reconnects exactly them and re-verifies the
  full mesh. `TestCluster` adds `sever` / `partition` / `heal`, capability-gated
  exactly like its pillar-1 hooks. `DistTransport` and erly are untouched; the
  only new public surface is additive `LocalCluster` / `TestCluster` methods,
  same shape as the pillar-1 kill/restart primitive.

- **Frame-level wire faults: drop, reorder, duplicate (LANDED, increment 2;
  additive to `dreamvm-node`, still test-gated).** These keep the link nominally
  up but perturb individual messages. A `LinkFaultController` on `DreamNode` is
  consulted in the inbound drive loop (`poll_all`, between the concurrent
  gather and the per-peer route), keyed by source peer `NodeName`; it is empty
  in production and does *not* change `DistTransport` or erly. It faults only the
  SEND family (`Send`/`RegSend`/`SendSender`/`AliasSend`/`AltactSigSend`);
  control frames always pass through in order, so the connection's bookkeeping is
  never corrupted. Reordering and dropping decoded frames after the wire
  delivered them never desynchronises the byte stream; it is a receiver-side
  simulation of "what if b saw these messages dropped / doubled / out of order".
  Verbs are deterministic (`drop_messages(count)`, `reorder_messages(window)`
  releasing each full window reversed, `duplicate_messages(count)`), so tests do
  not flake. Installed via a `SetLinkFault` distribution-control request and
  surfaced as capability-gated `TestCluster` / `LocalCluster` verbs. Time-based
  `delay` is deferred to the pillar-3 virtual clock (a wall-clock delay flakes; a
  drive-count delay is a confusing unit).

- **Byte-level corruption + a true in-memory transport (CROSS-CUTTING: flag
  before building).** "Corrupt a frame's bytes" and "nothing touches real TCP"
  both require raw bytes with no socket. The only ways to get there are (a) a new
  public `DistTransport` arm in the production `dreamvm-distribution` crate that
  owns a `tokio::io::DuplexStream` and drives erly's sans-IO
  `Connection`/`Handshake` directly, or (b) generalising erly's `DistConnection`
  from concrete `TcpStream` to `AsyncRead + AsyncWrite`. Both change a public
  production transport surface (DREAM's `DistTransport` enum, or erly's transport
  types), which is exactly the pluggable-transport (TLS/mTLS/in-memory) trait the
  contract review is supposed to reserve. Per the workspace escalation rule this
  shape is not committed unilaterally: it is co-designed with the transport-trait
  reservation as its own increment. The two shapes and the recommendation are
  written up in ADR 0035 (proposed): a new `DistTransport::InMemory` arm in
  `dreamvm-distribution` vs generalising erly's `DistConnection` over
  `AsyncRead + AsyncWrite`, with the generic (erly-first) recommended as the
  reserved pluggable-transport trait. Until that call is made the fault verbs run
  over the existing loopback transport, which is hermetic and
  per-cluster-isolated (each cluster owns a private EPMD lease on an OS-assigned
  port) even though it is real TCP.

Judgment: partition/heal is the highest-value verb pair and the one the
`partition_heal` dogfood needs, and it lands with no cross-cutting change.
Byte-corruption and the TCP-free in-memory transport are bundled into the
transport-trait decision rather than smuggled in through a test seam.

#### Status: connection-level partition / heal / sever landed (increment 1)

Increment 1 (connection-level): `TestCluster` gains `sever(a, b)`,
`partition(&[..], &[..])` (sever every cross-group link), and `heal()`
(reconnect every severed link and re-verify the mesh); `LocalCluster` gains the
same over its `NodeName` API plus `severed_links()`. Dogfood: `partition_heal`
is re-expressed over `TestCluster`: a single-link sever (`n3` stays connected
to both sides), `nodedown` observed by the survivors, then `heal` and `nodeup`.

Increment 2 (frame-level): `TestCluster` / `LocalCluster` gain
`drop_messages(from, to, count)`, `reorder_messages(from, to, window)`,
`duplicate_messages(from, to, count)`, and `clear_link_fault(from, to)`, backed
by the `DreamNode` `LinkFaultController` described above. Dogfood: over a
committed `msg_probe` collector fixture, `a` sends a sequence to a collector on
`b`; with two messages dropped `b` records `[3, 4, 5]`, and with a reorder window
of three it records `[3, 2, 1]`, while the link stays up. All verbs are
capability-gated on `TestCluster`.

The in-memory transport and byte-corruption remain the cross-cutting decision
described above.

### 3. Virtual time

Status quo: `timer:sleep`-laden tests, `assert_receive` timeouts tuned to CI
load, libraries that inject a clock module by hand. Time is the single
largest source of BEAM test flake and slowness.

DREAM owns the timer wheel per VM. A test-capability VM can freeze time,
advance it explicitly, or run in "timeout compression" mode where parked
timers fire immediately in order whenever all processes are idle. A
30-second retry loop tests in microseconds, deterministically.

```elixir
DreamVM.Test.Clock.freeze(vm)
send_heartbeat_request()
DreamVM.Test.Clock.advance(vm, :timer.seconds(30))
assert_receive {:heartbeat_timeout, _}
```

Needs: a per-VM clock service seam (the timer wheel consults a VM-owned time
source instead of the OS clock), `erlang:monotonic_time` and friends routed
through the same source on test VMs, and a documented contract for what
`os:system_time` does under frozen time. This is the highest
value-per-difficulty pillar: the seam is narrow and the payoff is every
timeout test in every user's suite.

#### Design (recorded before wiring): one chokepoint, zero production cost

Every monotonic reader in DREAM already funnels through two free functions in
`dreamvm-timer` (layer 5): `now_ms()` / `now_ns()`. The timer wheel is
deliberately clock-free (it takes an explicit `now`), so *timer arming, timer
firing, and `erlang:monotonic_time` all read those two functions*, roughly
twenty call sites across `dreamvm-sched` and `dreamvm-process` plus the BIF.
That single chokepoint is the seam.

The clock service is a `VirtualClock` (an `AtomicBool enabled` + `AtomicI64
mono_ns`, layer 5, no new deps) installed into a `dreamvm-timer` **thread-local**
by the scheduler at slot start, exactly where it already installs the current-VM
globals. `now_ns()` becomes: if a virtual clock is installed on this thread and
enabled, return its `mono_ns`; else the unchanged `Instant`-epoch read. A
production VM installs no virtual clock, so its path is one thread-local check
plus the identical OS read; the perf-sacrosanct constraint is met without an
`Arc` clone or a lock on the hot path (the borrow-free thread-local read is
cheaper than the existing `current_or_fallback()` Arc RMW). The twenty monotonic
call sites are **not touched**: virtualising `now_ns()` virtualises all of them.

The wall-clock BIFs (`erlang:system_time`, `os:system_time`, `os:timestamp`,
`erlang:timestamp`, `erlang:now`) read `SystemTime::now()` in
`dreamvm-bif-erlang`, separately. Under a virtual clock they instead compute
`monotonic + time_offset`, the OTP identity `system_time == monotonic_time +
time_offset` that `time_epoch()` already captures once at boot. So freezing or
advancing the single virtual monotonic value moves system time coherently, and
`time_offset/0` stays the fixed boot snapshot (single-time-warp semantics, which
DREAM already reports). On a production VM these BIFs keep their exact current
`SystemTime::now()` path behind the same thread-local check.

Clock contract under a test VM (recorded here):
- `erlang:monotonic_time` returns the virtual monotonic value; frozen means
  constant, `advance(D)` adds `D`.
- `erlang:system_time` / `os:system_time` / `os:timestamp` / `erlang:timestamp`
  return `virtual monotonic + time_offset`; they do **not** read the OS
  wall clock. Under frozen time they are constant; `advance` moves them.
- `erlang:now/0` stays strictly increasing (its microsecond spin still bumps a
  counter), so repeated calls under frozen time each advance by 1 us, the same
  behaviour OTP's `now/0` has against a stuck clock.
- `erlang:time_offset/0` is the fixed boot offset, unchanged by freeze/advance.
- Ownership: `VmRegistries` (layer 6) holds the `Arc<VirtualClock>`; the
  scheduler installs it into the `dreamvm-timer` thread-local per slot and clears
  it at slot end, alongside `set_current_vm`.

Verbs (capability-gated, scheduler-owned effects): `freeze` (capture the real
monotonic now, then hold), `advance(duration)` (bump `mono_ns`, then poke every
scheduler's `sched_inbox_notify` so a timer-parked scheduler wakes and its next
slot's `expire_timers` fires the now-due timers), and `unfreeze`. Timer
integration falls out of the chokepoint: an armed `receive ... after` reads
virtual now, so under frozen time its deadline never passes until `advance`
moves virtual now past it. The one scheduler change is the park path: under a
virtual clock, `do_park_until_next_timer` must not real-sleep to a *virtual*
deadline (that would wait wall-clock seconds for time that is frozen). It caps
the nap so the scheduler re-checks virtual now shortly after an `advance` (see
the status note below for how this and the daemon idle path each stay bounded).

Timeout compression (parked timers fire immediately once every process is idle):
at the `Drained` park decision, a compression-mode virtual clock advances
`mono_ns` straight to the next timer deadline instead of parking, so a retry
loop's backoffs collapse to milliseconds with no explicit `advance`. Landed as
a second increment on the freeze/advance verbs (see the status note below).

Production VMs are unaffected: no virtual clock is installed, the thread-local is
absent, every time read takes its current OS path, and the surface does not
exist for pure-BEAM code. Capability-gated at VM construction, exactly like the
other pillars.

#### Status: live-VM clock and BEAM veneer retired

On the current runtime, virtual time exists only in `SimVm`: the simulated
kernel clock moves through `SimVm::advance_timers_to`, and `Vm` and `LiveVm`
read the real clock. The live-VM `TestClock`, timeout compression, and the
capability-gated `dreamvm_test:freeze/0`, `advance/1`, `unfreeze/0`, and
`compress/0` BIFs described below were implemented on the former scheduler and
`dreamvm-timer` crates and were deleted with them. A `dreamvm_test:*` call now
raises `undef` on every VM. Restoring them needs freeze/advance control over a
live VM's kernel clock and capability-gated BIF presence in the core BIF table;
[beam-test-veneer.md](beam-test-veneer.md) keeps the design. The notes below
record the retired implementation.

The `dreamvm-timer` clock seam (the injectable per-VM monotonic source wired
through every time reader) landed first. On top of it:

- **Capability.** `VmRegistries::virtual_clock_capable` gates the per-slot
  install. It is granted at VM construction: the embedded `VmConfig` gains
  `virtual_clock_capable(bool)` (default off; production VMs never install a
  clock), and `Scheduler::enable_virtual_clock` flips it before the scheduler
  moves onto its thread, returning the control handle. A VM that never enabled
  it yields a typed `ClockCapabilityError` from `Vm::test_clock` /
  `LiveVm::clock`, so the surface is unreachable from production or pure-BEAM.
- **Verbs.** `TestClock` (the Rust analogue of `DreamVM.Test.Clock`) exposes
  `freeze` / `advance(Duration)` / `unfreeze` / `compress`; each routes its wake
  through the scheduler-owned `sched_inbox_notify`.
- **Timeout compression.** `TestClock::compress` engages a mode where an idle
  scheduler (empty run queue) jumps virtual now straight to the next timer
  deadline instead of parking; `Scheduler::compress_idle_virtual_clock`,
  called at the top of both park bodies (`do_park_for_io` for the daemon drive,
  `do_park_until_next_timer` for the synchronous drive). A retry loop's 30 s
  backoffs collapse to milliseconds with no explicit `advance` and no
  per-attempt synchronization. It is suspended, falling back to a normal park,
  whenever a real async-I/O source (an in-flight trap, an armed socket, or an
  open port) is pending, so a test mixing real I/O with virtual time never skips
  the wall-clock time that I/O waits on. `unfreeze` leaves the mode. Production
  VMs pay one relaxed atomic load at their idle-park boundary and never engage.
- **Park path.** The synchronous run-loop drive (`run` / `run_entry` ->
  `do_park_until_next_timer`, used by `Vm::run_scheduled` and boot-eval) caps
  its nap at a couple ms whenever an enabled virtual clock is installed, so it
  re-checks virtual now shortly after an `advance` instead of real-sleeping to a
  virtual deadline. The daemon/host-runtime drive already re-drives on its 1 ms
  idle-park backstop, so it needs no separate cap. Production VMs
  (`virtual_clock_enabled()` false) keep their exact real-deadline sleep.
- **Dogfoods.** `dreamvm-test/tests/virtual_clock.rs`: (1) freeze/advance:
  freezes time, starts a compiled monitor that parks on a 30-second `receive
  ... after`, proves the timeout is held while frozen, then advances across the
  deadline and observes it fire; (2) compression: a compiled retry worker
  that backs off 30 s between ten attempts reports exhaustion in milliseconds
  under `compress`, with no explicit `advance`. Both deterministic, ~ms rather
  than tens of seconds.
- **BEAM veneer (pillar 3's `dreamvm_test` / `DreamVM.Test.Clock`).** The
  BEAM-facing door landed, capability-gated per
  [ADR 0036](../../decisions/0036-biftable-capability-axis.md): `dreamvm_test:freeze/0`
  / `advance/1` / `unfreeze/0` / `compress/0` (Rust `#[bif]`s over the same
  `VirtualClock`) plus the `DreamVM.Test.Clock` Elixir companion, absent on a
  production VM and driving BEAM timeout tests on a clock-capable one. Design +
  status: [beam-test-veneer.md](beam-test-veneer.md).

One footgun surfaced and is worth recording: only a *bytecode* `receive ...
after` (or `timer:sleep`) arms a wheel timer that virtual now governs. An
interpreted `erl_eval` receive-after does not, so it neither parks at a virtual
deadline nor compresses. Both dogfoods therefore drive a compiled fixture. For
the freeze/advance dogfood there is a second reason: an external call that
yields between an announcement send and the arm (e.g. `timer:sleep`) can land
the arm after the manual `advance`, so that fixture keeps `Sink ! armed` and
its `receive ... after` in one uninterrupted slot, a message fence, not a
wall-clock settle. Compression sidesteps that race entirely: it advances to
whatever deadline is armed, so it needs no arm/advance ordering.

### 4. Determinism and seed replay

Status quo: concurrency bugs reproduce by luck. Concuerror does systematic
interleaving exploration but needs instrumentation, scales poorly, and is not
part of anyone's daily loop. FoundationDB/TigerBeetle-style deterministic
simulation testing has no BEAM analogue at all.

DREAM's endgame: a simulation mode where scheduling decisions, message
interleavings across the in-memory transport, timer firing order, and any
runtime randomness all derive from one seed. A failing distributed test
prints its seed; the seed reproduces the failure exactly; a shrinker searches
neighboring schedules for a minimal interleaving. This is the feature no BEAM
has ever had and the one that makes "validate distributed system correctness
locally" real.

Honest scoping: this is a v0.9+ program. It requires pillar 2's in-memory
transport, pillar 3's virtual clock, a deterministic scheduler pick order,
and an audit of every `rand`/entropy source in the runtime. What v0.8 should
do is reserve the seams (clock as a service, transport as a trait, scheduler
pick order behind a policy) during the API contract review so the program
does not require breaking public contracts later. Run N seeds across cores
as the parallel soak mode once it exists.

### 5. State visibility and failure forensics

Status quo: a failed `assert_receive` says "no message matched" and nothing
else. Finding out *why* means adding prints or attaching dbg. Post-failure
state is gone.

DREAM can answer "why did this fail" mechanically, because the harness owns
the tables:

- Mailbox snapshots: on assertion failure, show the target's actual mailbox,
  decoded, with a structural diff against the expected pattern.
- Process-tree snapshots: the supervision tree with each process's status,
  current call, and reductions at failure time.
- Trace-sequence assertions: declare an expected causal sequence
  (`spawn -> call -> reply -> exit`) and assert it against captured trace
  events, with the divergence point highlighted.
- Incident bundles: a failed test emits one artifact (mailboxes, tree, recent
  trace ring, node topology) instead of a bare assertion message.

The backlog's test-helper candidates (readable state snapshots, delivery
assertions, truncation-aware differential errors, incident bundles) are this
pillar; the cluster/testing program and those entries should merge rather
than proceed separately.

Needs: scheduler-owned snapshot reads (coherent at slot boundaries), a term
structural-diff printer in `dreamvm-term` (also useful for differential test
output), and a bounded trace ring per test VM.

### 6. Runtime invariant monitors

Status quo: you assert at the end of a test. Nothing watches invariants
*during* execution; a mailbox that ballooned to 100k messages mid-test and
drained again is invisible.

DREAM's scheduler can check declared invariants continuously and cheaply at
slot boundaries:

```erlang
dreamvm_test:invariant({mailbox_depth, '_', under, 1000}),
dreamvm_test:invariant({heap_words, WorkerPid, under, 500_000}),
dreamvm_test:invariant({no_process_named, temp_worker, after_test}).
```

A violated invariant fails the test at the moment of violation with the
pillar-5 forensics attached. The "no leaked processes / ETS tables / ports at
test end" variant kills an entire class of cross-test pollution that ExUnit
users currently debug by bisecting test order.

Needs: a per-VM invariant registry consulted by the scheduler at slot
boundaries (cost only when the capability is on), plus end-of-test sweep
hooks in the three front ends.

### 7. Parallel-safe mocking: per-VM code overlays and capability sandboxes

Status quo: meck rewrites a module globally through the code server;
`async: false`, global pollution, load-order hazards. Mox is behaviour-only
and requires the code under test to have been written for injection.

DREAM loads code per VM. A test VM can carry a module *overlay* ("in this VM,
`os:timestamp/0` is this fixture, `httpc:request/1` is that stub"), without
touching any sibling VM. Mocking becomes parallel-safe by construction, and
un-mockable-by-design code (hard calls to `os:`, NIF-backed modules) becomes
mockable because the VM, not a rewriting library, owns dispatch.

The same mechanism inverted is a capability sandbox: "this VM's test may not
open sockets / spawn ports / write files," asserted by the runtime rather
than by hope. That is also the void-space answer to deterministic tests that
accidentally depend on the network.

Needs: per-VM module overlay in the code path (the loader is already
VM-scoped; the overlay is a shadowing layer), an interception point that
keeps BEAM-compat intact when the capability is off, and a deny-list hook at
the port/socket/file effect boundaries (shares design with the child-command
resolver already in the backlog).

### 8. Snapshot fixtures

Status quo: every integration test re-boots the app or shares one booted
instance and fights over state. Ecto's SQL sandbox is the only
checkpoint/rollback experience BEAM developers have, and it stops at the
database.

DREAM: boot the application once, snapshot the VM, and start every test from
a copy-on-write fork of that snapshot. Suite setup cost collapses to
per-suite instead of per-test, and every test still gets pristine state.

Deferred to a later-wave VM snapshot and restore design. When a production
snapshot and restore lifecycle is introduced, design its contract with the
fork-for-tests consumer in mind alongside serverless startup rather than
building a test-only snapshot format first.

### 9. Cross-boundary hooks

Status quo: the two ecosystems test in isolation. A BEAM test cannot express
"and now assert what the Rust side saw"; a Rust test drives BEAM code through
whatever surface exists but cannot stand in *for* BEAM code. The boundary
itself (where mixed applications actually break) is the least-tested layer.

The space, from either direction:

- **BEAM test calling Rust fixtures**: register a Rust test service and call
  it as `DreamVM.Test.rust(:fixture_name, args)`, no gen_server ceremony,
  typed decode on the Rust side, one line on the BEAM side.
- **Rust standing in for BEAM, BEAM standing in for Rust**: swap either side
  of a service boundary with a double written in the other language. A Rust
  `TypedGenServer` mock replaces an Elixir worker (fast, typed, no BEAM code
  to compile in the test); an Elixir module replaces a Rust service (lets the
  BEAM team test their side without building the Rust crate).
- **Rust closures as BEAM funs**: pass a Rust closure where BEAM code expects
  a fun: a `handle_call` override, a comparator, a callback. Today that
  requires a registered process and a protocol; ergonomically it should be
  one combinator on the test VM.
- **Test-scoped BIF interception from Rust**: override `rand:*`,
  `os:timestamp`, `net_adm:ping` per VM with a Rust closure. This is the
  primitive pillars 3 and 7 compile down to, and it deserves direct exposure
  for cases the packaged pillars do not cover.
- **Typed event hooks into Rust observers**: subscribe a Rust callback to
  send/spawn/exit/registry events on a test VM and assert on the collected
  stream with Rust types, instead of parsing trace messages. (The C7 kernel
  event surface is the substrate; this is its test-facing dress.)
- **Assertion bridging**: a Rust assertion failure inside a BEAM-driven test
  surfaces in ExUnit with decoded terms and the Rust backtrace; an Erlang
  assertion inside a Rust-driven scenario surfaces in the cargo test output
  the same way. Failures cross the boundary with their evidence intact.
- **Scenario once, drive from either side**: a scenario written as data
  (spawn these, partition that, expect this sequence) executable from both
  `cargo test` and ExUnit, so mixed teams share one integration suite.

Needs: most items are thin dress over seams that exist (typed services,
kernel events) or are already owed (BIF interception is pillar 3/7's
mechanism). The genuinely new design work is the fun-shaped Rust closure and
the assertion/evidence bridging. High leverage relative to novelty.

### 10. Spec-driven property testing and the user-facing differential

Status quo: PropEr/StreamData generate from hand-written generators; nobody
generates adversarial gen_server messages from a `-spec`; linearizability
checking means exporting to Jepsen by hand. DREAM's own differential
discipline (same input, DREAM vs C BEAM) is internal-only.

DREAM can offer:

- Term generators driven by typespecs: `dreamvm_test:fuzz(Mod)` reads specs
  and dialyzer facts, generates conforming and boundary-adversarial calls,
  and shrinks counterexamples structurally (the Rust side already has codec
  property strategies queued in the backlog).
- History capture for external checkers: record call/return histories from a
  cluster test in a Jepsen/Elle-compatible format, so users get
  linearizability checking without us reimplementing a checker.
- The differential harness as a product: "run this suite against DREAM and
  against the pinned OTP, diff the observable behavior", for library
  authors who want to certify against both, and coincidentally a coverage
  amplifier for our own compatibility program.

### 11. Deterministic performance assertions

Status quo: performance regression tests on wall time are CI noise; nobody
gates a library on "this got slower" because the signal is unusable.

DREAM charges reductions deterministically for a fixed schedule. With virtual
time (pillar 3) and eventually seeded scheduling (pillar 4), a test can
assert a *reduction budget* (`assert_budget(fn, 50_000 reductions)`) and
get a stable, host-independent performance gate. Allocation budgets
(process-heap words) follow the same shape. This turns performance into an
ordinary CI assertion, which no BEAM shop has today.

Needs: pillar 3 first; a documented statement of which operations charge
deterministically; and honesty in the docs about what the budget does not
measure (native code cycles, GC timing).

## Sequencing

Value against dependency order, not strict priority:

1. **Pillar 2 seam + pillar 1 wrapper**: fault injection hook and the
   per-test cluster experience over `LocalClusterConfig`. Immediately
   dogfoodable; the transport trait is co-designed with the API review.
2. **Pillar 5 forensics**: merges with the existing test-helper backlog
   entries; no new runtime seams beyond snapshot reads and the term diff.
3. **Pillar 3 virtual clock**: narrow seam, giant payoff; unblocks 11.
4. **Pillar 9 cross-boundary hooks**: mostly dress over existing seams; do
   the BIF-interception primitive here since 3 and 7 need it anyway.
5. **Pillar 7 overlays/sandboxes**, **pillar 6 invariants**: independent
   after the interception primitive exists.
6. **Pillar 10**: after the verbs settle; generators can start earlier on
   the Rust side.
7. **Pillar 4 DST**, **pillar 8 snapshot fixtures**, **pillar 11 budgets**:
   v0.9-scale; v0.8's job is reserving their seams.

The BEAM-facing `dreamvm_test` / `DreamVM.Test` veneer lands *last* in each
pillar, after the Rust verbs have been dogfooded by our own suites; the
Erlang-visible surface is the hardest to rename. Its build is proposed in
[beam-test-veneer.md](beam-test-veneer.md): the dispatch primitive is
[native-module-export.md](../native/native-module-export.md) (already built for the
LiveView adapter); the new work is capability-gating the module's *presence* so
it is absent on production, and pillar 3 is the recommended first veneer.

## Guardrails

- Capability-gated at VM construction; absent means absent, not disabled.
- Pure-BEAM code on a default VM observes BEAM semantics unchanged; every
  pillar is additive (stewardship: beam-compatibility.md).
- One implementation, three doors: the BEAM modules never grow semantics the
  Rust API lacks.
- Integrate with ExUnit/common_test/eunit as helpers, hooks, and case
  templates. Do not build a test runner.
- Determinism features must be un-adoptable by production configs: simulation
  mode is a test-capability build of the VM composition, not a flag on a
  production VM.
- Every inspection goes through scheduler-owned effects; no torn reads.
- Differential honesty: in-process simulation is the fast loop, an
  occasional real-OTP-cluster run of the same scenario is the oracle that
  keeps it honest.

## Relationship to existing work

- The backlog's "Test-helper ergonomics" candidates fold into pillar 5.
- The loom/proptest/erlfuzz infrastructure entries are internal quality work
  and stay where they are; pillar 10 is the user-facing cousin.
- The transport trait is shared with the distribution-policy and future
  TLS/mTLS transport work; design once in the API contract review.
- The child-command resolver shares its allow/deny policy shape with
  pillar 7's capability sandbox.
- Boot snapshots (triggered work) gain a second consumer in pillar 8; the
  snapshot contract should name both.
