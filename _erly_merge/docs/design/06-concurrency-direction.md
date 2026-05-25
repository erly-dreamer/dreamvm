# 06: Concurrency Direction

This document is the master strategy for concurrency in rizer.
It defines who the toolbox serves, what runtimes are supported
at each tier, how capability crates are split, how the pool
tier (blocking and async) is built, and how local protocol
hosting composes. The five ADRs that follow (0028-0032) each
formalise one slice of this strategy; this doc is the place to
look first for the overall picture.

## Where to start

If you are picking this up cold and looking for the literal
next action:

1. **Read `CLAUDE.md` and `docs/process/bootstrap.md` first**
   (they point here).
2. **Check `docs/process/plan.md`** for the current *Now*
   item. If the concurrency-direction docs are in flight, the
   *Now* item is part of the merge sequence; otherwise the
   *Now* item is later work that may or may not relate.
3. **Read `docs/process/concurrency-buildout-plan.md`** for
   the wave-by-wave action plan. Phase 1 (the rename sweep)
   is the head of the queue once the docs land.
4. **Read the ADRs in numeric order** (0028 through 0032) for
   the formal decisions.
5. **Read the relevant scope doc** in `docs/crates/` for the
   specific crate you are about to touch.

If you are picking this up as a designer / reviewer rather
than an implementer: this document is the master strategy.
Read it end-to-end, then the ADRs, then
`07-concurrency-patterns.md` for the consumer-facing view.
The walkthrough at `08-cluster-member-walkthrough.md` shows
how the most ambitious pattern composes.

## Audience

The primary audience is production-grade tool builders writing
Rust software that participates in BEAM clusters. Specifically:

- **High-performance native Rust services** that connect to BEAM
  as a peer: a Rust-implemented Redis-protocol server backed by a
  BEAM cluster, a queueing system, an analytics ingest pipeline.
  Many client connections on the application side; typically
  10-100 BEAM peers; latency and throughput per-RPC matter.

- **Custom BEAM-equivalent runtimes in Rust.** Authors building
  their own actor system, scheduler, or OTP-equivalent in Rust
  who need to speak Erlang distribution as their inter-node
  protocol. They bring their own scheduler and process model;
  they consume rizer's sans-io codecs and state machines without
  inheriting a runtime.

- **Cluster-member orchestration controllers and Rust-side
  OTP-equivalent applications.** Long-running Rust services that
  participate as visible BEAM nodes: distributed caches, leader-
  election coordinators, control planes, observability agents.
  They accept incoming connections from peers, register names,
  host gen_server-style services, and participate in cluster-
  wide protocols (`pg`, `global`, supervision).

- **Analyser CLIs and short-lived tools** that connect to one or
  more BEAM nodes to ask questions: dump processors, fleet-survey
  scripts, ad-hoc diagnostic tools. Latency does not dominate;
  bringing tokio in is a wart these consumers should not pay.

- **Embedded / edge / laptop deployments** of any of the above.
  A Pi running an orchestration controller, a developer running
  a fleet observer locally, an edge gateway hosting a small
  cluster member. CPU and memory efficiency matter; an idle
  service should not draw scheduler load.

The toolbox is not aimed at producing one shape of product. It
is aimed at giving each of these consumer profiles a stack of
small, focused crates that compose cleanly without forcing a
runtime, framework, or topology decision they did not make
themselves.

## Foundational disciplines, unchanged

The following remain non-negotiable across this strategy:

- **ADR 0002 (sans-io foundation and protocol)**: `rizer-erldist`,
  `rizer-epmd`, `rizer-rpc`, `rizer-etf`, format crates, and
  every other foundation-tier crate stays sans-io. No `tokio`,
  no `async-std`, no `mio` at those tiers. ADR 0028 (below)
  clarifies that the sans-io discipline applies to where I/O is
  *driven*, not to where the trait *types* live.

- **ADR 0008 (differential testing)**: codec and protocol crates
  carry their oracle. Async I/O adapters inherit the oracle of
  their sans-io codec per ADR 0016.

- **ADR 0004 (identity types live once)**: `rizer-symbols` owns
  atoms, pids, refs, node names. Async / sync clients share
  these identity types byte-for-byte; no parallel hierarchies.

- **ADR 0009 (same-layer DAGs allowed)**: capability triplets
  may have intra-tier edges (the sync client and async client
  both depend on the codec). The xtask layer-rule already
  allows this.

- **Layered architecture**: `cargo xtask check-layers` enforces
  the rule. The new tier of async-client crates and host crates
  must be assigned layers and documented; the layer map grows
  with the workspace.

## Tiered topology, runtime by runtime

The runtime axis splits crates above the sans-io tiers into
parallel blocking + tokio columns. The I/O adapter tier is
ALSO runtime-split (and lives parallel to the codec tier, not
under it -- adapters and codecs are both consumed by clients
without inter-tier dependency).

```
                  +------------------------------------------------+
   Application -- |             end-user binaries / libraries      |
                  +------------------------------------------------+
                  | Layer 8: rizer-pg-host-blocking,               |
   Host         --|          rizer-supervisor-host-blocking,       |
                  |          rizer-genserver-blocking, ...         |
                  |          (also: -tokio siblings)               |
                  +------------------------------------------------+
                  | Layer 7: rizer-node-blocking | rizer-node-tokio |
   Node         --+------------------------------------------------+
                  | Layer 6: rizer-dist-pool-blocking | -tokio     |
   Pool         --+------------------------------------------------+
                  | Layer 5: rizer-supervisor-blocking | -tokio,   |
   Client       --|          rizer-pg-blocking | -tokio, ...       |
                  +------------------------------------------------+
                  | Layer 5: rizer-rpc-blocking | rizer-rpc-tokio  |
   RPC driver   --+------------------------------------------------+
                  | Layer 4: rizer-supervisor (codec), rizer-pg,    |
   Codec        --|          rizer-cluster, ... (sans-io, shared)  |
                  +------------------------------------------------+
                  | Layer 3: rizer-erldist-blocking | -tokio,       |
   I/O adapter  --|          rizer-erldist-tls-blocking | -tokio   |
                  +------------------------------------------------+
                  | Layer 2: rizer-erldist, rizer-epmd, rizer-rpc  |
   Protocol     --|          (sans-io, shared)                     |
                  +------------------------------------------------+
                  | Layer 1: rizer-symbols, rizer-etf, rizer-iff,  |
   Foundation   --|          ...  (sans-io, shared)                |
                  +------------------------------------------------+
```

The diagram shows logical position. The actual layer numbers
are assigned by `crates/xtask/src/main.rs::layer_map` and may
differ slightly (the layer map is the authoritative source).
Notably:

- The I/O adapter tier (layer 3) is consumed by capability
  clients (layer 5) and by the pool (layer 6), but NOT by
  the codec (layer 4) or by rpc (layer 2 / 5 depending on
  sub-crate). Codec and adapter are independent siblings,
  not one under the other.
- The capability client and rpc driver are both at layer 5
  but in different functional roles (client uses driver).
  Same-layer DAGs (ADR 0009) permit this.
- The host tier sits at layer 8, above Node at layer 7. The
  host depends on Node and can depend on capability clients
  for cross-cluster queries.

Sans-io tiers (foundation, protocol, capability codec) are
single crates (no runtime split): same crate serves both
sync and async consumers. The I/O adapter, RPC driver,
client, pool, node, and host tiers each split into blocking
and tokio columns. The protocol stays sans-io so a future
runtime can slot in by adding a new I/O adapter without
touching the protocol tier.

Tiers from bottom up, with runtime allowance at each:

| Tier | Examples | Runtime allowed |
|---|---|---|
| Foundation (formats, identity) | `rizer-etf`, `rizer-symbols`, `rizer-iff` | sans-io only |
| Protocol (sans-io codecs) | `rizer-erldist`, `rizer-epmd`, `rizer-rpc` | sans-io only |
| I/O adapter | `rizer-erldist-blocking`, `rizer-erldist-tokio` | runtime-specific |
| Capability codec | `rizer-supervisor`, `rizer-pg`, `rizer-cluster` | sans-io only |
| Capability client (sync) | `rizer-supervisor-blocking`, `rizer-pg-blocking` | blocking |
| Capability client (async) | `rizer-supervisor-tokio`, `rizer-pg-tokio` | tokio |
| Pool (sync) | `rizer-dist-pool-blocking` | blocking |
| Pool (async) | `rizer-dist-pool-tokio` | tokio |
| Node (sync) | `rizer-node-blocking` (rename from `rizer-node`) | blocking |
| Node (async) | `rizer-node-tokio` (rewrite, see below) | tokio |
| Protocol host (sync) | `rizer-pg-host-blocking`, `rizer-supervisor-host-blocking` | blocking (paired with sync Node) |
| Protocol host (async) | `rizer-pg-host-tokio`, `rizer-supervisor-host-tokio` | tokio (paired with async Node) |
| Application | end-user binaries / libraries | whatever the consumer picks |

The principle: each tier admits exactly the runtimes its
consumers need. Codecs are runtime-agnostic. Clients and pools
exist in pairs (blocking + tokio). Hosts inherit their node's
runtime. The protocol stays sans-io so any future runtime can
slot in by adding a new I/O adapter, without touching the
protocol tier.

The architecture doc (`docs/design/01-architecture.md`) will be
updated alongside the rename pass to reflect this.

## Adapter trait split

The `Adapter` trait at `rizer-erldist::connection::Adapter` is
the seam between the sans-io distribution-protocol state machine
and a concrete I/O implementation. Today it is sync-only:

```rust
pub trait Adapter {
    type Error: std::error::Error + Send + Sync + 'static;
    type Waker: AdapterWaker + Send + Sync + Clone + 'static;
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;
    fn waker(&self) -> Self::Waker;
}
```

The `Waker` associated type and `waker()` method are added per
ADR 0030 so the blocking pool can interrupt a worker's `poll()`
without spawning a second thread per peer.

The async sibling lives next to it, also in `rizer-erldist`
(sans-io; just type machinery; brings no runtime dep). Using the
[`trait-variant`](https://docs.rs/trait-variant/) crate (tokio-
developed, widely deployed):

```rust
#[trait_variant::make(AsyncAdapter: Send)]
pub trait LocalAsyncAdapter {
    type Error: std::error::Error + Send + Sync + 'static;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    async fn poll(&mut self) -> Result<Vec<DistEvent>, Self::Error>;
}
```

This generates two traits:

- `LocalAsyncAdapter` -- futures are not `Send`-bounded; for
  single-threaded async (`tokio::task::LocalSet`, glommio,
  per-core executors).
- `AsyncAdapter` -- futures are `Send`-bounded; the default for
  multi-threaded tokio (`tokio::spawn` across the work-stealing
  pool).

Both shapes share the source definition. Implementors choose
which they implement; consumers choose which they consume.

Two differences from the sync trait:

1. **No `Waker` associated type / `waker()` method.** Futures
   are intrinsically interruptible via `select!`, `abort`,
   drop. The waker is a blocking-only construct (ADR 0030).

2. **`poll()` returns `Vec<DistEvent>`, same as sync.** Async
   does NOT receive single events. The codec's
   `Closed`-exactly-once contract depends on batched delivery
   (events alongside `Closed` in the same return). A single-
   event async signature would force every adapter
   implementation to maintain an event queue with careful
   ordering. Since consumers never touch `adapter.poll()`
   directly (they go through `with_peer` / typed client
   methods), the "streaming ergonomics" are moot at the
   consumer level. Keep the batched shape; preserve the
   codec contract for free.

Both traits live in `rizer-erldist`. Neither pulls in tokio: the
async trait is just type machinery (RPITIT under the hood). The
runtime arrives only at the adapter-tier *implementor*
(`rizer-erldist-tokio`).

ADR 0028 formalises this split.

## Adapter waker for the blocking tier

The blocking pool's path to non-naive concurrency runs through
`Adapter::waker()`:

```rust
pub trait Adapter {
    type Error;
    fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    fn poll(&mut self, timeout: Duration) -> Result<Vec<DistEvent>, Self::Error>;

    /// Return a handle that interrupts the next (or in-progress) `poll`.
    /// The handle is `Send + Sync + Clone` and cheap to invoke.
    /// `wake()` is idempotent and lossy: spurious wakeups are allowed
    /// but lost wakeups are not.
    fn waker(&self) -> Box<dyn AdapterWaker>;
}

pub trait AdapterWaker: Send + Sync {
    fn wake(&self);
    fn clone_handle(&self) -> Box<dyn AdapterWaker>;
}
```

The blocking adapter (`rizer-erldist-blocking::DistConnection`)
implements `waker` via a self-pipe (`socketpair(2)` on POSIX,
`eventfd(2)` as a Linux fast path). The adapter's blocking
`poll` does `select(2)` (or `epoll_wait(2)`) over both the TCP
socket and the wakeup descriptor. When the coordinator calls
`waker.wake()`, the descriptor becomes readable, the poll
returns promptly, and the worker thread can pick up commands.

This gives the blocking pool a zero-idle-cost interruption
primitive without bringing in `mio` or any async runtime, and
without requiring a non-blocking adapter rewrite. ADR 0030
formalises this design.

## RPC state machine and driver tiers

The `rizer-rpc::Rpc` state machine already supports many
concurrent pending calls via `HashMap<PendingId, PendingEntry>`
plus reverse alias and spawn-ref indices. The state-machine
crate stays sans-io; what changes is the *driver* -- and the
driver tier doubles to match the runtime split.

### `rizer-rpc-blocking`

The existing crate. `drive(adapter, rpc, pending_id, timeout)`
drives ONE pending to completion synchronously by alternating
`adapter.poll()` and `rpc.on_event()` until the pending resolves
or the timeout elapses. Outbound messages get pulled via
`Rpc::take_outbound` between events. Cancel-on-timeout calls
`Rpc::cancel(id)` to mark the pending entry as a tombstone so
any late reply is absorbed silently.

Adds a `BlockingClient<A: Adapter, E>` reusable base where
`E` is a per-consumer concrete error enum (no `LiveError`
trait -- each capability client provides its own concrete
error type per the bound `E: std::error::Error + Send + Sync
+ 'static` plus the relevant `From` impls)
(renamed from the present `LiveClient`), used by
`rizer-X-blocking` capability clients that want pre-built
lifecycle / `run_rpc` machinery instead of rolling their own.

### `rizer-rpc-tokio` (new)

Provides the per-peer driver primitives consumed by the pool
and node tiers. It does NOT spawn its own per-peer task by
default; the pool / node tier owns task spawning so there is
exactly one task per peer in the workspace. The cross-tier
interaction table below names the relationship explicitly.

The crate's main offering is `AsyncRpcDriver<A: AsyncAdapter>`,
a state container holding:

- The adapter (consumed by the driver -- moved in at
  construction).
- The `Rpc` state machine.
- `HashMap<PendingId, oneshot::Sender<Status>>` -- reply wakers.
- An outbound queue used to decouple `adapter.send` latency
  from event-loop responsiveness.

The driver exposes a single `step(&mut self).await -> StepResult`
method that runs one inbound-event cycle plus a bounded number
of outbound sends, then yields. The host (pool / node task)
calls `step()` in its own loop and interleaves it with command
intake via `tokio::select!`.

```text
// Inside the pool / node per-peer task:
loop {
    tokio::select! {
        biased;
        cmd = cmd_rx.recv() => match cmd {
            Some(DriverCmd::Call { envelope, pending_id, reply_tx }) => {
                driver.register(pending_id, reply_tx);
                driver.enqueue_outbound(envelope);
            }
            Some(DriverCmd::Cancel { pending_id }) => {
                driver.cancel(pending_id);
            }
            Some(DriverCmd::Shutdown) | None => break,
        },
        step = driver.step() => match step {
            StepResult::Continue => {}
            StepResult::Closed { reason } => break,
            StepResult::AdapterError(e) => { /* emit lifecycle event */ break; }
        },
    }
}
```

`step()` internally:

1. Polls the adapter (`adapter.poll().await`).
2. Feeds each event through `Rpc::on_event`.
3. For events that resolve a `PendingId`, looks up the waker
   and calls `Rpc::take_status(id)` (the new method that
   reads-and-removes a resolved entry) to send the result.
4. Drains up to `MAX_OUTBOUND_PER_STEP` outbound messages via
   `Rpc::take_outbound` + `adapter.send`. Bounded so a large
   outbound burst yields between sends and command intake
   stays responsive.

The bounded-drain shape is the load-bearing decision: an
unbounded `while let Some(out) = rpc.take_outbound() {
adapter.send(out).await? }` blocks command intake during a
burst, defeating cancellation responsiveness. The bound is
configurable (default 64 sends per step -- chosen so common
bursts like atom-cache resync or fan-out across one peer
drain in one or two iterations while keeping cmd intake
responsive).

Standalone consumers (no pool, no node) get a thin wrapper
`AsyncClient<A: AsyncAdapter, E>` (with `E` as a concrete
per-consumer error type, NOT a trait bound) that spawns its
own driver task using the same `step()` loop. Most consumers
use the pool's `with_peer` instead and never touch the
driver directly.

`Rpc::take_status(id)` is added to `rizer-rpc` as part of
this work -- it replaces the existing `Rpc::poll(id)` for the
async path (the blocking driver's `Rpc::poll` continues to
exist; `take_status` is the resolution-by-id helper). See
the rizer-rpc-tokio scope doc for the full API.

### Supervision

The driver task can panic. Consumer-owned: the task's
`JoinHandle` is surfaced to the caller (or held by `Pool` /
`Node` in their respective tiers). When the task ends  -- 
panic, peer disconnect, or shutdown -- all outstanding
`oneshot::Sender`s drop, the receivers resolve to `Err(_)`,
and the corresponding `with_peer` / typed-method callers see
`PoolError::WorkerGone` or `NodeDown`.

This matches `rizer-node`'s deferred-reply pattern (ADR 0023):
the consumer owns the executor; the rpc crate owns the
protocol semantics; the seam between them is the channel.

### Cancellation propagation

- **Drop the future returned by `client.method().await`**:
  the `oneshot::Receiver` drops. The driver task can detect
  this between `step()` iterations via `tx.is_closed()` on
  each waker. The default `step()` implementation calls
  `Rpc::cancel(id)` proactively for any waker whose receiver
  is closed, preventing tombstoned pending entries from
  accumulating on long timeouts with many cancellations.

- **Codec call interruptibility**: a `client.method().await`
  inside a closure runs to completion or hits its timeout;
  the consumer cannot interrupt mid-codec-call by dropping
  the outer future, because the codec round trip is one
  `await`. Consumers needing mid-call interruption can pass
  a `tokio_util::sync::CancellationToken` to the codec
  method (where the method supports it) and use
  `tokio::select!` over the codec future + token.

- **Pool-level prompt cancellation**: use `Pool::with_peer`'s
  reply-channel pattern (`reply_tx.is_closed()` polled by the
  worker) or call an explicit `client.cancel(pending_id)`.
  The bare `await` shape is state-safe but not promptly
  cancellable inside a single codec call.

### Multi-pending and pipelining

`Rpc` supports many in-flight calls per peer (per existing
state-machine design). The async driver pipelines at the
state-machine level: multiple `client.method().await` calls
on the same client register their pending entries and dispatch
replies independently via the alias / spawn indices.

At the wire level, the dist protocol is ordered over one TCP
socket: outbound envelopes are sent in arrival order. So
"pipelining" here means many simultaneous requests in flight
with replies dispatching to their respective wakers, NOT
concurrent send/receive on the wire. This matches OTP-faithful
behaviour (one dist connection, ordered).

### Cross-tier interaction

| Tier | Uses rpc how |
|---|---|
| `rizer-erldist-{blocking,tokio}` | Provides the `Adapter` / `AsyncAdapter` impl; not an rpc consumer itself |
| `rizer-rpc-blocking` | Owns the state machine + the blocking `drive()` driver + `BlockingClient<A, E>` base |
| `rizer-rpc-tokio` | Owns the `AsyncRpcDriver<A>` state container + `step()` method + `AsyncClient<A, E>` standalone wrapper |
| `rizer-dist-pool-blocking` | One worker thread per peer; the worker holds `AsyncRpcDriver`-blocking equivalent (the existing per-peer `Rpc` + drive loop) inline |
| `rizer-dist-pool-tokio` | One tokio task per peer; the task drives `AsyncRpcDriver<A>::step()` interleaved with command intake. Pool owns task spawning; rpc-tokio is a library used by the pool |
| `rizer-node-{blocking,tokio}` | Same pattern as pool, plus the inbound path: a `NodePeerHandle` is itself an `Adapter` whose `poll` split-routes inbound (RPC replies to the rpc driver; everything else into the Node) |
| `rizer-X-{blocking,tokio}` (capability clients) | Wrap `BlockingClient<A, E>` / `AsyncClient<A, E>` -- the standalone-shape entry point |
| `rizer-X-host-{blocking,tokio}` | Hosts gen_server-style logic against the Node's mailbox primitives; does not use rpc directly |

No tier spawns a per-peer task on top of the pool's per-peer
task. One physical task per peer; the task owns the driver
state. Standalone `AsyncClient` consumers (no pool) spawn
their own task and call the same `drive_loop` helper that
the pool's per-peer task calls -- the loop body is defined
once in `rizer-rpc-tokio` and used by both.

## Pool tier: two pools, both first-class

### Blocking pool (`rizer-dist-pool-blocking`)

- **Topology**: thread-per-peer. Each peer owns one OS thread
  running a `worker_loop` that holds the adapter and the per-peer
  `Rpc` instance.
- **Interruption**: workers block in `adapter.poll(LONG_TIMEOUT)`
  using `select(2)`-on-socket-plus-pipe. The coordinator wakes
  a worker by sending on the command channel and then calling
  `waker.wake()`.
- **Idle cost**: zero userspace CPU. Workers sit in the kernel
  blocked on `select`. Each thread costs ~8KB stack; for 1K
  peers that is ~8MB.
- **Scale**: comfortable to ~1-2K peers; engineering reason for
  the bound is OS thread count, not the design.
- **Public API**: `with_peer(node, |adapter| f(adapter))` blocks
  the caller until the worker runs the closure on its adapter
  and returns. `fan_out(op, per_peer_timeout)` dispatches to
  every healthy peer's worker in parallel and collects results.
- **Closes**: the three pool-level audit findings (connector-
  blocks-tick, serial-per-peer-poll, probe-blocks-tick). All
  three resolve simultaneously because per-peer work happens on
  per-peer threads.

### Async pool (`rizer-dist-pool-tokio`)

- **Topology**: task-per-peer by default. One `tokio::spawn`-ed
  task per peer owns the adapter and `Rpc`. Internal config
  knob allows multiplexed mode (one task drives N peers via
  `select!`) without changing the public API; see "Multiplexing"
  below.
- **Idle cost**: zero CPU. Tasks parked on `await` consume
  nothing.
- **Scale**: comfortable to ~100K peers/process in task-per-peer
  mode; multiplexed mode pushes that further if needed.
- **Public API**: `with_peer(node, async |adapter| { ... })`
  awaits the closure run on the worker task. `fan_out` is
  natively parallel.
- **Lifecycle**: tokio's `AbortHandle` / drop semantics give
  clean shutdown. `Pool::shutdown().await` joins all worker
  tasks gracefully.

### Public API symmetry

Both pools expose the same shape, differing only in `async`:

```rust
// Blocking
let result = pool.with_peer(&node, |adapter| {
    let mut session = Session::new(adapter);
    session.do_thing()
})?;

// Tokio
let result = pool.with_peer(&node, |adapter| async move {
    let mut session = Session::new(adapter);
    session.do_thing().await
}).await?;
```

This is deliberate: consumers familiar with one pool find the
other obvious. ADR 0030 formalises the blocking pool's design;
the tokio pool's design follows from ADR 0028.

### Multiplexing as a config knob

The tokio pool supports two internal topologies:

```rust
pub enum PoolLayout {
    /// One tokio task per peer. Cleanest panic isolation.
    /// Default. Scales comfortably to ~100k peers/process.
    TaskPerPeer,

    /// One coordinator task drives up to `peers_per_task` peers
    /// via `select!`. Lower per-peer overhead at very high N.
    /// Trade-off: a panic in one peer's logic risks the whole
    /// multiplexer.
    Multiplexed { peers_per_task: NonZeroUsize },
}
```

The internal `PeerActor::step` method (which does one iteration
of "poll adapter + drain cmd channel + handle events") is shared
between layouts. Task-per-peer mode runs each actor in its own
`tokio::spawn`; multiplexed mode runs a coordinator that drives
N actors via `FuturesUnordered` or `select!`. ~90% code reuse.

This is a runtime config knob, not a Cargo feature flag.
Mutually exclusive features are a known Rust antipattern (Cargo
features are additive by convention); runtime config avoids the
problem entirely. Defaulting to `TaskPerPeer` is the right
starting point. Multiplexed is a follow-on once a workload
measures task overhead dominance.

## Capability crate triplet

The canonical shape for "talk to OTP module X over distribution"
is three crates:

```
rizer-X            sans-io codec
                   encoders, decoders, typed shapes, codec error
                   pure functions over `rizer_etf::Term`
                   no `Adapter`, no I/O, no runtime

rizer-X-blocking   blocking client
                   `XClient<A: Adapter>` wrapping
                   `LiveClient<A, XError>`
                   methods drive via `rizer-rpc-blocking::drive`

rizer-X-tokio      async client
                   `XClient<A: AsyncAdapter>` wrapping
                   the async equivalent
                   methods drive via `rizer-rpc-tokio`
```

The codec is the hard work (~70% of LOC in practice). Each
client crate is thin (~15% each) and exists primarily to wire
the codec to its runtime's driver.

### Why three crates, not feature-gated

Cargo features are additive. If consumer A depends on
`rizer-supervisor-live` with `tokio` and consumer B depends on
it with `blocking`, both flags become active in the workspace,
producing either a compile error or undefined behaviour from
cfg conflicts. Mutually-exclusive runtime selection via Cargo
features is a well-known anti-pattern.

Three crates, each clean, each independently consumable.

### What the BYO-scheduler consumer gets for free

A consumer who brings their own runtime (custom BEAM-equivalent,
glommio, smol, etc.) can use the codec directly without pulling
in any client crate:

```rust
use rizer_supervisor::{
    encode_which_children_call, parse_which_children_reply, sup_local
};
use rizer_etf::{Atom, Term};

let envelope = encode_which_children_call(sup_local(Atom::from("my_sup")));
// ... user's own scheduler sends the envelope and receives the reply ...
let children = parse_which_children_reply(reply, "which_children")?;
```

The wire shape IS the public API. No reverse-engineering, no
peeking at private modules.

### Comparison with alternatives

| Aspect | Duplicate per runtime | Driver-generic | Codec + thin clients |
|---|---|---|---|
| Crate count | 2x existing | 1x existing | 3x existing |
| Wire shape duplication | High | None | None |
| Wire-shape change blast | All clients | One crate | One crate (codec) |
| BYO-scheduler DX | Reverse-engineer | Plug into Driver | Use the codec directly |
| Function-color barrier | Unaffected (two impls) | Hits it | Avoids it (codec is color-blind) |
| Existing precedent | Older `-live` crates | None | `rizer-supervisor`, `rizer-pg`, `rizer-global`, `rizer-net-kernel` |
| Feature-flag risk | n/a | n/a | n/a |

The codec + thin clients pattern wins on every axis. The
existing phase-9.5 crates (per ADR 0017) are the template. ADR
0029 broadens that pattern to the workspace-wide canonical
shape.

## `-live` rename sweep

Every `-live` capability crate already has a sans-io codec
sibling. The sweep is pure rename: `rizer-X-live` becomes
`rizer-X-blocking`. The unsuffixed `rizer-dist-pool` and
`rizer-node` gain the `-blocking` suffix as well. See ADR 0032
for the full convention and `sweep/rename-and-async-buildout.md`
for the execution plan.

## Host crates: local protocol participation

When a Rust process needs to BE a BEAM node (not just talk to
one), it needs to respond to peer queries against OTP modules
that the peer expects to be available. The host-side surface is
distinct from the client-side codec and warrants its own crate.

Naming: `rizer-X-host` is the local-server-side participant in
protocol X. It composes with `rizer-node-blocking` or
`rizer-node-tokio` to register handlers for incoming peer
messages and reply on their behalf.

### Initial set

- `rizer-pg-host` -- local participation in `pg` process-group
  scopes. Cluster-wide multi-node lock-set protocol; non-trivial
  but well-documented in OTP `kernel/src/pg.erl`.
- `rizer-global-host` -- local participation in `global` (cluster-
  wide name registry with quorum locking). Heavier than pg
  (`new_nodes`, `lock_set`, `async_del_name`, ...). Many
  consumers will not need this and can use pg instead.
- `rizer-supervisor-host` -- local supervisor tree built atop
  `rizer-node`'s mailbox + spawn + link/monitor machinery.
  Restart strategies (`one_for_one`, `one_for_all`,
  `rest_for_one`, `simple_one_for_one`).
- `rizer-genserver` -- gen_server callback model. `init`,
  `handle_call`, `handle_cast`, `handle_info`, `terminate`.
  Sync (consumer-drives) and async (tokio task-per-process)
  variants both useful.
- `rizer-code-host` -- respond to peer `code:*` queries
  against a consumer-supplied module table.
- `rizer-erpc-host` -- ergonomic wrapper over
  `Node::SpawnDecision::Defer` with a worker pool. Sync and
  tokio variants; the sync variant uses a `crossbeam` channel
  with a thread pool, the tokio variant spawns a task per
  request.
- `rizer-io-host` -- handle io_protocol messages targeting our
  group leader. Peer-side `io:format` traffic gets dispatched
  to a consumer-supplied sink (stdout, log, capture buffer).
- `rizer-net-kernel-host` -- respond to `net_kernel:nodename`,
  `get_state`, etc. Some consumers will want this to look like
  a normal-shaped node; others will not bother.

### Layer position

`rizer-X-host` crates are inherently `rizer-node`-bound. They
sit above `rizer-node-blocking` / `rizer-node-tokio` in the
layer map. They are not sans-io; they hold mutable state
(registries, group memberships, supervision trees) and run
inside the node's drive loop or task.

### Naming distinction with codecs

The capability codec `rizer-X` and the host crate `rizer-X-host`
are two different things:

- `rizer-X` (codec): encode/decode the wire shape; used both by
  clients (calling out) and by hosts (responding in).
- `rizer-X-host`: the hosting machinery, registration, callbacks.

A future `rizer-pg-host` would depend on `rizer-pg` (codec) for
wire encoding and `rizer-node-tokio` (or `-blocking`) for the
node it composes with.

ADR 0031 formalises the host-crate family.

## Library dependencies

The strategy reaches for well-known, broadly-deployed crates.
No exotic deps.

### Sans-io tier (unchanged)
- No runtime, no I/O, as today.

### Blocking adapter tier
- `nix` -- POSIX wrappers for `select(2)`, `socketpair(2)`,
  `eventfd(2)`. The adapter waker is implemented via these.
  `nix` is the workspace-standard POSIX shim.

### Blocking pool tier
- `crossbeam-channel` -- preferred over `std::sync::mpsc` for
  multi-producer multi-consumer channels with `select`. Small,
  no runtime, well-maintained, ubiquitous.

### Async adapter tier
- `tokio` -- runtime, `net`, `time`, `sync`. The de facto Rust
  async runtime.
- `tokio-rustls` -- TLS over tokio sockets. `rustls` is already
  in the workspace for `rizer-erldist-tls-blocking`.
- `bytes` -- buffer management. Likely already in use; the codec
  may benefit from `Bytes` for zero-copy decoding.
- `futures-util` -- basic combinators (`FuturesUnordered`,
  `join!`, etc.).

### Async trait machinery (sans-io tier)
- `trait-variant` -- generates the `LocalAsyncAdapter` /
  `AsyncAdapter` pair from one source definition. Tokio-team
  developed, no runtime, widely deployed.

### Optional, judgement-call
- `parking_lot` -- faster `Mutex` / `RwLock` than std. Consider
  for hot paths in the pool tier; defer if profiling does not
  show contention.
- `tracing` -- structured logging. Foundation crates do not log;
  pool tier may. See "Tracing and observability" below.

No dep is brought in casually. Each addition will be motivated
in the crate that introduces it.

## Tracing and observability

Per ADR 0002 and `docs/stewardship/resilience.md`, foundation
crates do not log -- they return data. The pool tier (layer 6)
is application-tier and may emit structured logs.

The strategy is `tracing`-crate spans at the pool tier:

- `pool::add_peer` -- span over the peer lifecycle.
- `pool::with_peer` -- span over each call.
- `pool::fan_out` -- span over each fan-out, with per-peer
  sub-spans.
- Worker / actor errors -- `tracing::warn!` or `error!` with
  structured context.

The async pool benefits from `tokio-console` integration for
debugging task topology, but this is opt-in (a feature flag,
which IS appropriate here because it is additive).

The codec tier remains silent (no `tracing` dep). The blocking
pool tier may or may not adopt `tracing`; defer that decision
until the first consumer surfaces a need.

## Tests

### Discipline inheritance from existing ADRs

- **ADR 0008** (differential testing oracles): codec crates
  carry their oracle. Both `-blocking` and `-tokio` clients
  inherit the codec's oracle per ADR 0016 (adapter-crate
  carve-out): the wire shape is tested at the codec; the
  clients are thin wrappers that do not introduce new
  wire-level behaviour.
- **ADR 0010** (view-crate oracle inheritance): also applies
  where a `-tokio` client is a "view" over the codec.
- The async pool gets integration tests but no ADR-0008
  oracle (it is a pool, not a protocol; same as the blocking
  pool today).

### Blocking path
- Existing pattern continues: `rizer-otp-harness::MockAdapter`
  for unit tests; `OtpFixture` for real-OTP integration tests.

### Async path
- `MockAdapter` gets an async sibling: `MockAsyncAdapter`. Same
  test fixture mechanism; the harness owns both.
- Real-OTP differential tests run against the same OtpFixture
  scaffolding. The async client should produce byte-identical
  envelopes to the blocking client; a sibling-equivalence
  oracle (run the same query through both clients against the
  same OTP fixture, compare the wire trace) is straightforward
  to add once both clients exist for a given capability.

### Host-crate tests
- Host crates need a different shape of test: they answer peer
  queries rather than initiate them. The test scaffolding is
  "spin up a real OTP peer that issues the query; verify our
  host responded the way OTP itself would respond." For
  `rizer-pg-host`, that means a real BEAM node running pg
  against our node and asserting it sees us in the scope.
  For `rizer-supervisor-host`, it means a real peer calling
  `supervisor:which_children` and getting an OTP-shaped reply.
  This is differential testing of host behaviour, but with the
  oracle role reversed -- OTP is the consumer and we are the
  service.
- `rizer-otp-harness` needs to gain a "real-OTP-as-client"
  fixture shape alongside its existing "real-OTP-as-server"
  shape.

### Cancellation tests
- Every async public API gets a cancellation-safety test: drop
  the future mid-flight, verify the pool state is consistent
  (no leaked pendings, no stuck wakers).
- The pool's drop semantics are tested explicitly.

### Pool topology tests
- Both `TaskPerPeer` and `Multiplexed` layouts run the same
  test suite. The layout is a config knob; tests parameterise
  over it.

## Cancellation safety and drop semantics

Tokio cancellation is dropping a future mid-`await`. Every async
public API in rizer must be cancellation-safe: dropping the
returned future at any await point must leave the pool, RPC
state, and adapter in a consistent state.

### State-safe vs promptly-cancellable

These are different properties. The async strategy aims for
*state-safe* across the board and *promptly-cancellable* where
the API contract allows.

- **State-safe** means: drop the future, the pool / RPC state
  stays consistent. No leaked pendings, no stuck wakers, no
  half-applied operations. Guaranteed.

- **Promptly-cancellable** means: drop the future, the work
  stops as soon as possible. NOT always guaranteed. A closure
  inside `with_peer` runs on the worker task; the worker has
  to *check* for cancellation between operations. Inside a
  codec call (`client.which_children(timeout).await`), the
  consumer cannot interrupt mid-operation -- the codec finishes
  the round trip (or hits the per-call timeout) before
  cancellation is observed.

The mechanism: `with_peer` allocates a `oneshot::Sender<R>`
(or equivalent reply channel). Dropping the caller's future
drops the receiver, which the worker observes via
`reply_tx.is_closed()`. The worker checks `is_closed()`
between operations and short-circuits to call `Rpc::cancel`
on any pending IDs before exiting the closure.

Concrete implications:

- **`pool.with_peer(node, |a| async move { ... })`**: if dropped
  before the worker task has started the closure, the closure
  is discarded cleanly. If dropped during the closure, the
  worker observes the dropped reply receiver at the next
  inter-operation checkpoint and calls `Rpc::cancel` on any
  pending IDs.
- **`pool.fan_out(op, timeout)`**: dropping the fan-out future
  cancels every in-flight per-peer call. Each cancellation
  propagates as a closed reply receiver per peer.
- **`Pool` drop**: the pool's `Drop` impl signals shutdown to
  every worker task via channel close; tasks complete their
  current iteration and exit. For tokio, a `Pool::shutdown()`
  method offers explicit `.await`-able shutdown for cases where
  drop-time best-effort is not enough.

The blocking pool has analogous semantics:

- **`with_peer` blocked in the worker**: if the caller is
  interrupted (panic, drop the result), the worker still
  completes its closure call; the result is discarded. The
  worker remains healthy for subsequent calls.
- **`Pool` drop**: workers receive `Shutdown` via cmd channel,
  the coordinator calls `waker.wake()` to interrupt blocked
  polls, threads exit and are joined.

### Holding a client across operations

The closure shape supports a session-style usage where one
client is held across multiple calls:

```rust
pool.with_peer(&node, |adapter, rpc| {
    let mut client = SupervisorClient::with_adapter(adapter, rpc);
    let children = client.which_children(timeout)?;
    let counts = client.count_children(timeout)?;
    Ok((children, counts))
})?
```

The closure can be arbitrarily long-running. While it runs,
other consumers' `with_peer` calls on the same peer queue
behind it on the worker's cmd channel (per-peer serialisation
is correct anyway: one TCP socket per peer, operations must
be sequenced). For tokio the same shape works with `async move`:

```rust
pool.with_peer(&node, |adapter, rpc| async move {
    let mut client = SupervisorClient::with_adapter(adapter, rpc);
    let children = client.which_children(timeout).await?;
    let counts = client.count_children(timeout).await?;
    Ok((children, counts))
}).await?
```

## Backpressure

The pool tier's channels need a backpressure model:

- **Inbound events** (`WorkerEvent` from workers to coordinator):
  bounded channel. When full, workers' attempts to push new
  events block (sync) or `.await` (async) until the coordinator
  drains. This applies backpressure on peer traffic -- if the
  consumer does not call `tick` or `poll_events` fast enough,
  per-peer polling slows.
- **Pool events to consumer** (`PoolEvent`): bounded with
  configurable cap; `EventsDropped { dropped: N }` marker on
  overrun. This matches the existing pool's behaviour
  (configurable via `PoolConfig::max_pending_events`).
- **Per-peer cmd channels**: bounded. A consumer flooding one
  peer's worker with `with_peer` calls applies backpressure on
  the consumer's submission rate, not on other peers.

This composes naturally with tokio's `mpsc::channel` (returns
`SendError` when closed, `await`s when full) and crossbeam's
`crossbeam_channel::bounded` (returns `SendError` when closed,
blocks when full).

## `rizer-node-tokio` is a rewrite, not a port

`rizer-node` today is single-threaded by design, with state in
`Rc<RefCell<NodeCore>>`. The scope doc explicitly notes
"cross-thread use is the actor pattern via `NodeReplyHandle`."
This means `Node` is `!Send`.

The tokio sibling cannot be a mechanical translation. The
ownership model needs redesign:

- **Option A**: replace `Rc<RefCell<NodeCore>>` with
  `Arc<Mutex<NodeCore>>`. Every public method becomes a lock
  acquisition. Contention on the drive-loop hot path. Simple
  to reason about.
- **Option B**: the Node becomes a tokio actor. One task owns
  `NodeCore` exclusively; all public operations route via
  command channel + oneshot reply. Higher per-op latency, no
  lock contention.

The right choice surfaces with the host-tier-1 buildout  -- 
host crates (`rizer-genserver`, `rizer-supervisor-host`) need
specific Node API patterns (handler registration, sys-message
routing) not yet built. Building those host crates on
`rizer-node-blocking` first lets the API surface stabilise
before it's locked into both runtimes. `rizer-node-tokio`
therefore lands after host tier 1 (blocking) settles the Node
API; host tier 1 (tokio) follows `rizer-node-tokio`. See
the roadmap for the full sequence.

## Stewardship updates required

The strategy contradicts several existing repo statements. They
need to be updated before this strategy lands (else fresh-eyes
agents reading the existing docs will push back). See
`updates/stewardship-and-scope-updates.md` for the full list.
Headline items:

- ADR 0002 keeps the sans-io discipline at foundation and
  protocol tiers; it explicitly carves out the pool tier and
  above as runtime-permissive. ADR 0028 supersedes the
  pool-tier ban implied in 0002's prose.
- ADR 0017 broadens from "phase-9.5 BIF wrappers" to "the
  general capability-triplet pattern" -- ADR 0029 supersedes
  with the broader framing.
- `docs/crates/rizer-dist-pool.md` is rewritten as
  `rizer-dist-pool-blocking.md` plus a sibling
  `rizer-dist-pool-tokio.md`. The "async runtimes are out of
  scope" section is removed.
- `docs/crates/rizer-node.md` is rewritten as
  `rizer-node-blocking.md` plus a sibling
  `rizer-node-tokio.md`.
- The roadmap (`docs/design/02-roadmap.md`) gains the host-crate
  tier and the tokio-buildout wave.
- The architecture doc (`docs/design/01-architecture.md`) is
  rewritten to reflect the runtime-tiered topology.
- The bootstrap doc (`docs/process/bootstrap.md`) gains a
  pointer to `06-concurrency-direction.md`.
- The triage doc (`docs/stewardship/triage.md`) gets updated
  example shapes to match the new direction.
- The "common shapes -> outcomes" list in `CLAUDE.md` is
  updated: tokio at pool tier is now permitted; the old
  "decline" rule moves to "decline at foundation/protocol".

## Concurrency patterns

A separate document (`design/concurrency-patterns.md`)
enumerates the eight patterns consumers might use, the stack
each composes, and example sketches. That doc is for consumer-
facing eventual documentation; this strategy doc is for the
project's internal direction.

## Shipped in v0.1, NOT deferred

The following capabilities, previously framed as deferred, are
in scope for the v0.1 buildout per the aggressive-deferral-
closure direction:

- **`Multiplexed` pool layout** (`PoolLayout::Multiplexed`):
  shipped alongside `TaskPerPeer` in v0.1 of
  `rizer-dist-pool-tokio`. The `PeerActor::step` abstraction
  is shared between the two layouts; multiplexed mode adds
  a coordinator task that drives N actors via
  `FuturesUnordered`. ~200 lines on top of the task-per-peer
  path. No reason to ship it later.

- **Single-threaded async pool** (`rizer-dist-pool-tokio-local`):
  ships in Wave 3 alongside `rizer-dist-pool-tokio`. Serves
  Pattern G consumers. ~200 lines of internal differences
  (Rc / LocalAsyncAdapter instead of Arc / AsyncAdapter);
  same public API surface.

- **`Pool::shutdown(timeout)` helper on the blocking pool**:
  shipped in v0.1, symmetric with the tokio pool's
  `Pool::shutdown().await`. Closes a graceful-shutdown gap
  in the blocking sibling.

- **Tracing instrumentation** at the pool tier (both blocking
  and tokio): shipped in v0.1. Pool tier and above are
  permitted to log per ADR 0028; lifecycle events get
  `tracing::info!` / `warn!`, per-`with_peer` calls get
  `tracing::instrument` spans. Foundation and protocol crates
  remain silent.

- **`tokio-console` integration**: shipped behind a `console`
  Cargo feature in `rizer-dist-pool-tokio` and
  `rizer-node-tokio`. Opt-in only; no runtime cost when the
  feature is off.

- **Per-peer reconnect policy override**: `Pool::add_peer`
  gains an overload `add_peer_with_policy(node,
  policy_override)` that supersedes the pool-wide
  `PoolConfig::reconnect` for that specific peer. Closes the
  "per-peer reconnect" open question from the prior
  `rizer-dist-pool.md`.

## Open questions

These remain deferred with named engineering reasons:

1. **`rizer-node-tokio` ownership model**: `Arc<Mutex<NodeCore>>`
   vs actor pattern. Decision deferred to the Wave 5 host
   tier 1 buildout, which stabilises the Node API surface
   first. Not a "no consumer yet" deferral; sequencing.
2. **`parking_lot` adoption**: deferred until profiling shows
   std `Mutex` contention. Pre-optimisation otherwise.
3. **Multi-cluster controller first-class API**: today a
   consumer composes multiple `Pool` / `Node` instances
   manually. A `MultiClusterPool` or `ClusterFleet` type
   that manages instances + cross-cluster fan-out is real
   design work spanning pool / node / client tiers. Trigger:
   a consumer surfaces concrete shapes (cross-cluster
   transactional fan-out semantics, per-cluster identity
   negotiation, etc.).
4. **Bounded peer count + eviction policy on the pool**:
   today the pool grows unboundedly (subject to OS thread
   limit for blocking, tokio task budget for async). A
   bounded variant with `add_peer -> PoolError::AtCapacity`
   plus an eviction callback is real consumer-policy design.
   Trigger: a 10K+ peer deployment that needs admission
   control.
5. **`AbortHandle` exposure on per-peer tasks** (tokio pool):
   today `remove_peer` is the only way to terminate. Direct
   `AbortHandle` exposure is an ergonomic question; defer to
   first consumer asking for the shape.

## Backcompat posture

The project has no users and no published crates. There is no
backcompat constraint; the concurrency direction makes
whatever API and naming changes serve the design.
Post-1.0 stability obligations begin per ADR 0007 when the
project elects to draw that line.

## Summary

The strategy is one master idea expressed at every tier:

- **Codecs are sans-io and runtime-agnostic.** The wire shape
  is the public API.
- **I/O lives in adapter crates, one per runtime.** Sync today,
  async-tokio added; future runtimes slot in as new adapter
  crates without touching protocol code.
- **Pools and clients come in pairs** (blocking + tokio), sharing
  the codec, differing only in the I/O driver they use.
- **Hosting machinery (host crates) composes on top of a Node**
  and inherits its runtime.
- **Stewardship disciplines stay.** Sans-io at foundation /
  protocol; differential testing; identity types live once;
  layered architecture; per-crate scope docs.

The toolbox is composable from these tiers. A consumer assembles
the crates that match their use case (analyser, network service,
controller, BEAM-equivalent runtime) and the runtime they want.
No crate forces a runtime; no crate forces a topology; every
crate has a sharp purpose.
