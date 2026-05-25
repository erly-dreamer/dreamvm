# 05: Production patterns

The foundation crates support long-running Rust-side services that
participate as BEAM cluster peers, not just one-shot analysis tools.
This doc wires the foundation primitives together for that audience:
shutdown coordination, deployment shapes, observability hooks, pool
sharing across services in one process, and resource-limit guidance.

Per-crate scope docs cover individual concerns. This doc shows the
compositions a real production service ends up assembling. The node-
shape spectrum (`01-architecture.md`) and the `erly-` / `rizer-` split
framing (`00-overview.md`) name the audience; this doc names the
patterns that audience reaches for.

See also:
- `06-concurrency-direction.md` -- master concurrency strategy:
  sans-io / blocking / tokio runtime-axis tiering.
- `07-concurrency-patterns.md` -- 8 consumer-facing patterns
  (Pattern A through H) with a decision tree.
- `08-cluster-member-walkthrough.md` -- end-to-end example of the
  most complex shape (Pattern H, full cluster member).

## Graceful shutdown coordination

A long-running consumer of the foundation tier needs a defined
shutdown order. The foundation's lifecycle primitives compose into
the following sequence:

```text
1. Stop accepting new work (close inbound handlers; service-specific).
2. Drain in-flight RPCs (await pending Rpc::poll completions or
   call Rpc::on_disconnect to drain).
3. Run Anchor::cleanup_now for each outstanding anchor handle (best
   effort; failures logged, do not block subsequent shutdowns).
4. Pool::tick() one final time to drain pending events; then drop
   the Pool. Per-peer connections close cleanly via DistConnection's
   Drop impl (sends pending writes + closes socket).
5. Node::shutdown() if running rizer-node-blocking (Mode B/C). The acceptor
   stops; all subscribed mailboxes receive a terminal NodeDown event;
   peer registry drained.
6. Process exits.
```

Caveats worth knowing:

- Step 3's `cleanup_now` requires the connection to still be alive.
  If a peer is already disconnected, the anchor's `monitor_node`
  already fired cleanup on the peer side; the consumer's `cleanup_now`
  call returns an error that is benign in this context. Log and
  continue.
- Step 4's `Pool` drop is concurrent across peers: each
  `DistConnection`'s `Drop` runs on the thread that owns the `Pool`,
  but blocking on TLS close handshakes can take seconds per peer. A
  `Pool::shutdown(timeout)` helper that caps total drop time is a
  deferred-with-trigger candidate; the trigger is a consumer reporting
  a real production shutdown timing problem.
- Step 5's `Node::shutdown` blocks until all in-flight handshakes
  finish or fail. A `shutdown_timeout` argument bounds this; consumers
  running under orchestrators with hard kill deadlines should pass
  one.

The recommended shape is a consumer-side shutdown coordinator that
owns the `Pool`, the outstanding `Anchor` handles, and the optional
`Node`, and orchestrates the above. Sketch:

```text
struct ShutdownCoordinator {
    pool: Arc<Mutex<Pool<A>>>,
    anchors: Vec<AnchorHandle>,
    node: Option<Node>,
    rpc_states: Vec<Rpc>,
}

impl ShutdownCoordinator {
    fn shutdown(self, timeout: Duration) {
        // steps 1-6 from above, with the timeout split across the
        // steps that can block (drain RPCs, anchor cleanup, node
        // shutdown).
    }
}
```

The foundation does not provide this coordinator type. Each consumer
composes its services into one; the foundation supplies the
primitives.

**Tokio variant.** The same six-step sequence applies to the tokio
runtime stack. The blocking variant uses `crossbeam_channel` and
`JoinHandle::join` for step coordination; the tokio variant uses
`tokio::sync::oneshot` / `tokio::sync::broadcast` and
`JoinHandle::abort` (with an abort-timeout guard). The observable
shutdown guarantee is the same in both cases: peer connections close
cleanly and anchors are notified before process exit.

## Deployment shapes

The foundation supports several deployment shapes. Each has its own
assumptions about node identity, discovery, and reconnection.

### Kubernetes / containerized

- **Pod identity.** BEAM `NodeName` typically resolves to
  `app@pod-name.headless-svc.namespace.svc.cluster.local` or similar.
  StatefulSets give sticky names that survive restarts; Deployments
  give random suffixes that change on every roll.
- **Discovery.** `rizer-cluster-strategy::DnsStrategy` polls
  A-record changes against a headless service; pods coming and going
  surface as added / removed peers.
- **Cookie distribution.** Typically a Kubernetes Secret mounted
  into pods. Cookie file path is configurable via
  `rizer-cookie::ConnectOptions`.
- **Reconnection.** Aggressive backoff suits pods that churn often.
  Recommended: `ReconnectPolicy::ExponentialBackoff { initial: 1s,
  max: 30s, multiplier: 2.0, jitter_fraction: 0.3, max_attempts:
  None }`.
- **Liveness / readiness.** A Rust service exposes its own health
  endpoint. The foundation provides `DistConnection::health_check`
  for upstream-peer health; downstream-service health is consumer-
  specific.

### Bare-metal / VM

- **Fixed node names.** Set at deployment time; rarely change.
- **Discovery.** `rizer-cluster-strategy::StaticStrategy` with a
  configured node list, or `EpmdLocalStrategy` for peers on the same
  host.
- **Reconnection.** Moderate backoff. Peers are expected to be
  stable; long outages are unusual and benefit from being noisy.

### Local development / CI

- **Ephemeral nodes.** `rizer-otp-harness::OtpFixture` for tests
  and local repro; spins up real BEAM nodes against the pinned
  `mise.toml` toolchain.
- **Reconnection.** Rarely needed. Tests cycle nodes deliberately;
  the reconnect machinery is exercised in dedicated tests, not as a
  default behaviour.

## Observability hooks

Foundation crates emit events. The consumer-side observability
adapter translates those events into Prometheus / OpenTelemetry /
structured logs / whatever the deployment uses.

The event surface across the foundation:

- **`rizer-dist-pool-blocking::PoolEvent` (or `rizer-dist-pool-tokio::PoolEvent`).** `PeerUp` / `PeerDown` /
  `ReconnectAttempt` / `ReconnectFailed` / `ReconnectGaveUp`.
- **`rizer-erldist-blocking::DistConnectionEvent`
  (or `rizer-erldist-tokio::DistConnectionEvent`).**
  `HandshakeBegin` / `HandshakeComplete` / `TickSent` / `TickReceived`
  / `BackpressureWarning` / `BackpressureRecovered` /
  `PeerNotResponding` / `PeerClosed`. The tokio sibling emits
  symmetric event surfaces with matching variant names.
- **`rizer-node-blocking::NodeEvent` (or `rizer-node-tokio::NodeEvent`).** `PeerConnected` / `PeerDisconnected`
  / `InboundHandshakeFailed` / `SpawnRequest` / `NetKernelQuery` /
  `GlobalProtocol` / `MailboxBackpressureEngaged` /
  `MailboxBackpressureReleased` / `SubscriptionKilled` /
  `HandlerPanicked`.
- **`rizer-erldist-blocking::DistConnectionStats`.** Per-connection
  counters readable on demand (bytes in / out, ticks, RPC counts,
  backpressure waterline). Sampled, not pushed.

The observability adapter pattern:

```text
Consumer's observability adapter:

1. Subscribe to PoolEvents (Pool::poll_events on tick).
2. Subscribe to DistConnectionEvents per peer
   (DistConnection::lifecycle_events).
3. Subscribe to NodeEvents if running rizer-node-blocking or rizer-node-tokio.
4. Periodically read DistConnectionStats for each peer.
5. Translate each event / stat into the metrics or tracing system
   of choice.
```

The foundation does NOT provide a Prometheus exporter or
OpenTelemetry integration directly. Those carry heavy dependency
trees and per-deployment policy choices (label cardinality, scrape
endpoint shape, tracer init). The foundation provides the event
surface; the consumer wraps.

Future direction: a sibling `rizer-observability` crate could
provide canned adapters when a forcing function appears (a real
consumer asking for one). Out of scope today.

## Connection-pool sharing across services

A Rust process running multiple services in one binary (a
coordinator + a cache + a watcher) can share one `Pool` rather than
opening parallel connections to the same peer set:

- `Arc<Mutex<Pool<A>>>` shared across service handles.
- Each service operates on its own peer subset via `add_peer` /
  `remove_peer`.
- Lifecycle events are observed by a coordinator that fans out to
  interested services.

This is consumer architecture, not foundation API. The foundation
supports it because `Pool` is `!Sync` (a Mutex wrap serializes
access cleanly without the foundation having to pick a
synchronization policy).

The shape generalises: any time multiple Rust-side services in one
process want to talk to overlapping peer sets, one `Pool` plus an
event fan-out is preferable to N parallel pools.

## Resource limits

`rizer-node-blocking` does not impose hard limits on the number of
subscriptions, named processes, or in-flight RPCs. A misbehaving
consumer can exhaust memory before the OS or the orchestrator
notices. A production deployment configures its own limits.

Current shape:

- **Max subscriptions per Node.** Consumer-configurable in a future
  release; currently unlimited. Deferred per the `rizer-node-blocking`
  scope doc.
- **Max in-flight RPCs per Rpc state machine.** Same; deferred.
- **Mailbox memory.** Covered today by
  `MailboxOverflowPolicy::Backpressure` or
  `MailboxOverflowPolicy::KillSubscription`, per the `rizer-node-blocking`
  scope doc. The policy is per-mailbox; consumers pick.

The deferred items have explicit engineering reasons in the scope
doc; both are tracked as in-domain work for the relevant crate. This
section is a heads-up for production deployments to size their
processes accordingly. Concrete numbers depend on hardware and
workload; the foundation cannot pick them.
