# 07: Concurrency Patterns

This document enumerates the concurrency and async patterns
consumers of rizer might use, what crates each composes, and a
sketch of what the consumer code looks like. It is meant to be
consumer-facing: a developer landing on rizer's docs should be
able to find their use case here and trace it to a stack of
crates.

The companion strategy doc `06-concurrency-direction.md` covers
the project's internal design decisions; this doc covers the
public-facing pattern map.

## Pattern A -- Synchronous, single-threaded

**Use case**: simple CLI tool. Connect to one BEAM node, ask one
question, print the answer, exit. Latency is not critical.

**Stack**:
- `rizer-erldist-blocking` (adapter)
- `rizer-rpc-blocking` (driver)
- `rizer-<capability>-blocking` (typed client; e.g.
  `rizer-cluster-blocking`)

**Concurrency**: none. One thread, blocking calls.

**Sketch**:

```rust
use rizer_cluster_blocking::ClusterClient;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut client = ClusterClient::connect(&local, &peer, cookie, &opts)?;
    let apps = client.which_applications(timeout)?;
    for app in apps {
        println!("{}", app);
    }
    Ok(())
}
```

**Why this stack**: minimum dependency footprint. No tokio. No
worker threads. Binary size and startup time stay tight.

## Pattern B -- Synchronous, parallel via threads

**Use case**: fleet-survey CLI. Ask 100 nodes the same question,
collect results, print summary. Concurrency matters for latency
but the consumer prefers a synchronous programming model.

**Stack**:
- `rizer-erldist-blocking`
- `rizer-rpc-blocking`
- `rizer-dist-pool-blocking` (thread-per-peer with adapter
  waker)
- `rizer-<capability>-blocking` clients
- Optional: `rayon` for CPU-bound result processing

**Concurrency**: pool's per-peer worker threads run polls in
parallel. Main thread blocks on results.

**Sketch**:

```rust
use rizer_dist_pool_blocking::{Pool, PoolConfig};
use rizer_cluster_blocking::ClusterClient;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut pool = Pool::with_connector(config, |peer| connect_to(peer))?;
    for node in nodes {
        pool.add_peer(node);
    }

    let results = pool.fan_out(
        |adapter, rpc| {
            let mut client = ClusterClient::with_adapter(adapter, rpc);
            client.which_applications(timeout)
        },
        per_peer_timeout,
    );

    summarise(results);
    Ok(())
}
```

**Why this stack**: the consumer wants speed but does not want
to bring tokio in. The blocking pool's thread-per-peer model
(see ADR 0030) gives parallel polling without a runtime.

## Pattern C -- Async on tokio

**Use case**: a Rust-implemented Redis-protocol server, a
queueing system, a long-running analytics ingest pipeline. Many
concurrent application-side connections; per-RPC latency
matters; idle is cheap.

**Stack**:
- `rizer-erldist-tokio` (adapter)
- `rizer-rpc-tokio` (driver)
- `rizer-dist-pool-tokio` (task-per-peer)
- `rizer-<capability>-tokio` clients
- `tokio` + `tokio-rustls` + `bytes` + `futures-util`

**Concurrency**: tokio M:N scheduler. Tasks per peer, tasks per
incoming client, work-stealing pool.

**Sketch** (note: stable Rust uses `|adapter, rpc| async move
{ ... }` for async closures; the `async |adapter, rpc|` form is
nightly-only):

```rust
use rizer_dist_pool_tokio::{Pool, PoolConfig};
use rizer_cluster_tokio::ClusterClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let pool = Pool::with_connector(config, |peer| async move {
        connect_to(peer).await
    });
    for node in nodes {
        pool.add_peer(node).await;
    }

    let listener = tokio::net::TcpListener::bind("0.0.0.0:6379").await?;
    loop {
        let (stream, _) = listener.accept().await?;
        let pool = pool.clone();
        tokio::spawn(async move {
            handle_redis_client(stream, pool).await
        });
    }
}

async fn handle_redis_client(stream: TcpStream, pool: Pool) {
    // The closure captures by move and returns a future; the
    // `async move { ... }` is required on stable Rust. The
    // adapter and rpc references live for the closure's duration.
    let result = pool.with_peer(&node, |adapter, rpc| async move {
        let mut client = ClusterClient::with_adapter(adapter, rpc);
        client.which_applications(timeout).await
    }).await?;
    // ... write result back to redis client ...
}
```

**Multi-capability import sketch** (a single application using
several capabilities looks like this):

```rust
// Codec types (decoded reply shapes, encoders if needed):
use rizer_supervisor::{ChildInfo, ChildCounts};
use rizer_pg::Group;
use rizer_cluster::ClusterState;

// Runtime-specific clients (one per capability used):
use rizer_supervisor_tokio::SupervisorClient;
use rizer_pg_tokio::PgClient;
use rizer_cluster_tokio::ClusterClient;

// Pool:
use rizer_dist_pool_tokio::{Pool, PoolConfig};
```

The split-crate layout doubles the import-block size compared
to a single-crate-per-capability layout, but each line is
explicit about what it pulls in. Most projects also `use
rizer_etf::Term` and `rizer_symbols::{Atom, Pid, NodeName, Ref}`
once in their prelude.

**Why this stack**: tokio's M:N scheduler handles thousands of
concurrent operations cheaply. Idle peers cost nothing (parked
tasks). The async client surface composes naturally with the
consumer's own async code.

## Pattern D -- Async on a non-tokio runtime

**Use case**: a consumer using `smol`, `async-std`, `glommio`, or
a custom executor. They want async but not tokio.

**Stack**:
- `rizer-erldist` (sans-io codec)
- `rizer-rpc` (sans-io state machine)
- `rizer-symbols`
- Consumer-written `impl AsyncAdapter` (or `LocalAsyncAdapter`)
- Consumer-written driver using their runtime's primitives
- `rizer-<capability>` codecs (sans-io)

**Concurrency**: the consumer's runtime model.

**Sketch**:

```rust
// Consumer wires their own adapter:
struct SmolAdapter {
    stream: smol::net::TcpStream,
    // ... decoder state ...
}

impl AsyncAdapter for SmolAdapter {
    type Error = SmolAdapterError;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error> {
        // encode via rizer-erldist codec, write to smol stream
    }
    async fn poll(&mut self) -> Result<DistEvent, Self::Error> {
        // read from smol stream, decode via rizer-erldist codec
    }
}

// Consumer wires their own driver against rizer-rpc:
async fn drive_rpc<A: AsyncAdapter>(adapter: &mut A, rpc: &mut Rpc) {
    loop {
        let ev = adapter.poll().await?;
        if let Some(id) = rpc.on_event(&ev) {
            // signal the appropriate waker
        }
        while let Some(out) = rpc.take_outbound() {
            adapter.send(out).await?;
        }
    }
}
```

**Why this stack**: the sans-io discipline at the codec and
state-machine tiers is precisely what enables this case. The
consumer brings their runtime; rizer brings the protocol logic.

## Pattern E -- Hybrid sync/async

**Use case**: a tokio service that occasionally needs to run
CPU-bound or blocking-IO work that does not fit into the async
model (parsing a large crash dump, running a numeric
computation).

**Stack**: pattern C plus `tokio::task::spawn_blocking`. No new
rizer crates.

**Sketch**:

```rust
let crash_summary = tokio::task::spawn_blocking(move || {
    rizer_crashdump::parse(&dump_bytes)
}).await??;

let cluster_info = pool.with_peer(&node, |adapter, rpc| async move {
    ClusterClient::with_adapter(adapter, rpc).get_state(timeout).await
}).await?;
```

**Why this stack**: tokio handles the hybrid naturally.
`spawn_blocking` parks the blocking work on a thread pool;
the async runtime keeps moving.

## Pattern F -- Bring-your-own scheduler (custom BEAM-equivalent)

**Use case**: an author building their own actor system,
distributed cache runtime, or OTP-equivalent in Rust. They have
their own scheduler, process model, and IO loop; they need to
speak Erlang distribution but do not want to inherit any
runtime decisions.

**Stack**:
- `rizer-erldist` (sans-io codec + state machine)
- `rizer-rpc` (sans-io state machine)
- `rizer-symbols`
- `rizer-<capability>` codecs (sans-io, optional, as needed)
- Consumer-implemented IO loop driving the codecs

**Concurrency**: consumer's model entirely.

**Sketch**:

```rust
// Consumer's own scheduler drives the codec:
let mut decoder = DistDecoder::new();
let mut bytes_buf = BytesMut::new();

loop {
    let bytes = my_io_loop.read_bytes().await;
    bytes_buf.extend_from_slice(&bytes);
    while let Some(event) = decoder.next_event(&mut bytes_buf)? {
        my_scheduler.dispatch(event);
    }

    while let Some(envelope) = my_scheduler.next_outbound() {
        let bytes = encoder.encode(envelope);
        my_io_loop.write_bytes(&bytes).await;
    }
}
```

**Why this stack**: the consumer has the absolute most freedom.
Every runtime / topology / lifecycle decision belongs to them.
rizer provides the protocol semantics; nothing else.

## Pattern G -- Single-threaded async (`LocalSet` / per-core)

**Use case**: thread-per-core architecture where each core
owns its own dist connections and never shares state across
cores. `tokio::task::LocalSet` for !Send state, or glommio for
io_uring-on-Linux thread-per-core.

**Stack**: pattern C but using `LocalAsyncAdapter` (the
non-`Send`-bounded variant generated by `trait-variant`) instead
of `AsyncAdapter`.

**Concurrency**: single-threaded async per executor instance;
parallelism via multiple cores each with their own executor.

**Sketch**:

```rust
// Each core runs its own tokio current_thread runtime:
let rt = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()?;
let local = tokio::task::LocalSet::new();

local.block_on(&rt, async move {
    // Pool with LocalAsyncAdapter; !Send adapter type is fine here.
    let pool = LocalPool::with_connector(config, connector);
    // ... per-core work ...
});
```

**Why this stack**: per-core architectures avoid cross-core
synchronisation overhead. The `LocalAsyncAdapter` shape allows
adapters that hold `!Send` state (e.g., thread-local interner
references, per-core buffer pools).

**Status**: `rizer-dist-pool-tokio-local` ships alongside
`rizer-dist-pool-tokio` in Wave 3 of the buildout. It is the
same per-peer-task design with `Rc<RefCell<>>` + `LocalAsyncAdapter`
substituted for `Arc<Mutex<>>` + `AsyncAdapter`. ~200 lines of
internal differences; same public API surface as the multi-
threaded pool, minus the `Send` bounds.

## Pattern H -- Cluster member (visible BEAM node)

**Use case**: an orchestration controller, distributed cache
peer, leader-election service, or other long-running Rust
process that participates as a real BEAM node -- accepting
incoming connections, registering names, hosting gen_server-
style services, participating in cluster-wide protocols.

**Stack** (pick a runtime column; the rest of the stack
inherits): the tokio column is shown below; the blocking
column is the same crates with `-blocking` suffix instead of
`-tokio`.

- `rizer-node-tokio` (async runtime) -- the substrate
- `rizer-supervisor-host-tokio` for local supervision
- `rizer-pg-host-tokio` and/or `rizer-global-host-tokio` for
  cluster registries
- `rizer-genserver-tokio` for callback-style local processes
- `rizer-erpc-host-tokio` to handle incoming erpc spawn requests
- `rizer-io-host-tokio` to handle peer-side io_protocol traffic
- `rizer-code-host-tokio` to respond to peer code queries

**Concurrency**: tokio (if `rizer-node-tokio`) or single-threaded
drive loop with worker thread pool (`rizer-node-blocking`).

**Sketch**: see `docs/design/08-cluster-member-walkthrough.md`
for the end-to-end worked example (feature-flag service).

Quick shape:

```rust
use rizer_node_tokio::{Node, NodeConfig};
use rizer_genserver_tokio::{GenServer, CallReply, spawn_genserver};
use rizer_supervisor_host_tokio::{SupervisorHost, RestartStrategy, ChildSpec};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let node = Node::start(NodeConfig {
        name: "controller@host".into(),
        cookie: "secret".into(),
        ..Default::default()
    }).await?;

    let sup = SupervisorHost::with_node(&node, RestartStrategy::OneForOne);
    sup.start_child(ChildSpec::permanent("my_service", || async move {
        spawn_genserver(MyService::new()).await
    })).await?;

    node.run_until_shutdown().await
}
```

The walkthrough doc explains how each piece composes:
gen_call envelope flow, child spec semantics, name
registration, peer connection handling, graceful shutdown.

**Why this stack**: this consumer is the most ambitious. They
need every tier of the toolbox. The `-host` crates exist to
make local protocol participation ergonomic rather than
bespoke.

## When to pick which pattern

The questions go in this order -- the answer to the FIRST
question often dictates everything else.

```
1. Do peers need to call you (do you need to BE a BEAM node)?
   +-- Yes: pattern H, then continue to question 2 for the
   |        runtime sub-question (H itself splits into
   |        blocking / tokio / LocalSet sub-shapes per the
   |        Pattern H stack section above).
   +-- No: continue to question 2

2. Do you have your own scheduler / runtime?
   +-- Yes, custom (BEAM-equivalent runtime, glommio, smol):
   |     pattern F (BYO scheduler) or D (BYO async runtime)
   +-- No: continue to question 3

3. How many peers, and is the process long-running?
   +-- Single peer, short-lived (CLI tool):
   |     pattern A (synchronous, no pool)
   +-- Multiple peers, short-lived (fleet survey CLI):
   |     pattern B (blocking pool with thread-per-peer)
   +-- Long-running with significant concurrency:
   |     pattern C (tokio); pattern E if hybrid sync/async
   +-- Per-core thread-per-core deployment:
         pattern G (LocalSet -- ships in Wave 3 of the buildout)
```

The peer-count and inbound-required questions matter more
than "do you want async?" -- they're load-bearing for the
choice. A 3-peer CLI tool doesn't need async OR a pool. A
1000-peer observability service needs both.

## Patterns NOT supported (and why)

- **`async-std`-first first-class support**: ecosystem
  momentum has consolidated around tokio. A consumer using
  `async-std` can use pattern D (sans-io codec + their own
  adapter). We do not maintain `rizer-erldist-async-std`.

- **Embedded / `no_std`**: not on the roadmap. The codec might
  be made `no_std`-compatible in the future, but BEAM
  distribution semantics (atoms, refs, pids, dist handshake)
  do not fit comfortably in a `no_std` world.

- **WASM**: not on the roadmap. The dist protocol over a non-
  TCP transport is theoretically possible but no consumer has
  surfaced.

These exclusions are principled, not lazy. Each represents a
case where the cost/benefit is poor relative to the named
target audience.
