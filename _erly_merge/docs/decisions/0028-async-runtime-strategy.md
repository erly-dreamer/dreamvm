# 0028: Async runtime strategy

Status: Proposed
Date: 2026-05-24

## Context

ADR 0002 banned `tokio`, `async-std`, and `mio` at the
foundation and protocol tiers, and the prose was read by some
agents as a workspace-wide ban. The `rizer-dist-pool` scope doc
inherited that posture and named `rizer-dist-pool-tokio` as a
deferred sibling. The hand-off-doc design discussion on
2026-05-24 retired that framing: the project's stated audience
includes high-performance native Rust services (Redis-like
servers, queueing systems, analytics pipelines), long-running
observability agents on resource-constrained hardware
(Raspberry Pi), and cluster-member orchestration controllers.
All three groups need first-class async support, and several of
them need it specifically because per-task overhead and idle
CPU cost on tokio's M:N scheduler are dramatically better than
the alternatives.

The original ADR 0002 framing was protective: when the project
started, there was no concrete consumer demanding async; banning
it everywhere kept the foundation pure. With the audience now
explicit, the ban is correctly scoped only to the tiers where
sans-io serves the BYO-runtime consumer (pattern F in
`07-concurrency-patterns.md`). Above those tiers, runtime choice
is the consumer's call, and the toolbox needs to provide both
blocking and async variants of pools, clients, and node
machinery.

The blocking story also needs to be production-grade for
Raspberry Pi-class deployments: thread-per-peer alone is wrong
(constant 50ms wakeups hog the CPU on a Pi); see ADR 0030 for
the adapter-waker design that makes the blocking pool genuinely
idle.

## Decision

### Sans-io stays where it belongs

ADR 0002's sans-io discipline is preserved for:

- **Foundation tier**: `rizer-etf`, `rizer-symbols`, `rizer-iff`,
  every format crate. No runtime, ever.
- **Protocol tier**: `rizer-erldist`, `rizer-epmd`, `rizer-rpc`,
  every state-machine crate. No runtime, ever. Trait machinery
  for async (`AsyncAdapter`, see below) is type-only and does
  not pull in a runtime.
- **Capability codec tier**: `rizer-supervisor`, `rizer-pg`,
  `rizer-global`, `rizer-net-kernel`, every encode/decode crate.
  Sans-io.

### Tokio is first-class at the I/O adapter, pool, client, and
### node tiers

At those tiers, the workspace ships paired crates:

- `rizer-erldist-blocking` + `rizer-erldist-tokio`
- `rizer-erldist-tls-blocking` + `rizer-erldist-tls-tokio`
- `rizer-rpc-blocking` + `rizer-rpc-tokio`
- `rizer-dist-pool-blocking` + `rizer-dist-pool-tokio`
- `rizer-<capability>-blocking` + `rizer-<capability>-tokio`
- `rizer-node-blocking` + `rizer-node-tokio`

Each pair shares the codec and state-machine logic from the
sans-io tier. The blocking variant uses kernel-level blocking
I/O (`select(2)`, `socketpair(2)`, see ADR 0030). The tokio
variant uses `tokio::net` + `tokio-rustls`.

### The Adapter trait splits

`rizer-erldist::Adapter` (sync, existing) gains a sibling
`rizer-erldist::AsyncAdapter` (async). The async trait is
defined via the `trait-variant` crate so a single source
definition produces two flavours:

```rust
#[trait_variant::make(AsyncAdapter: Send)]
pub trait LocalAsyncAdapter {
    type Error: std::error::Error + Send + Sync + 'static;
    async fn send(&mut self, msg: DistMessage) -> Result<(), Self::Error>;
    async fn poll(&mut self) -> Result<DistEvent, Self::Error>;
}
```

`AsyncAdapter`'s futures are `Send`-bounded for multi-threaded
tokio. `LocalAsyncAdapter` is the non-`Send` variant for single-
threaded executors (`LocalSet`, glommio, per-core architectures).

The async trait differs from the sync trait in two ways:

1. **No `waker()` method**. Futures are intrinsically
   interruptible (`select!`, `abort`, drop); the waker is a
   blocking-only construct.
2. **`poll()` returns `Vec<DistEvent>` like the sync trait.**
   The codec's `Closed`-exactly-once contract depends on
   batched delivery (events arriving alongside `Closed` in
   the same return). Single-event semantics would push event
   queueing into every async adapter implementation;
   `Vec<DistEvent>` preserves the codec contract for free.
   Allocation cost is trivial, and consumers never touch the
   adapter's `poll()` directly (they go through `with_peer`
   and typed client methods).

Both traits live in `rizer-erldist`. Neither pulls in tokio.
The async trait via `trait-variant` is type-only machinery.

**Send-bound subtlety**: `trait-variant` generates the
`Send`-bounded `AsyncAdapter` by adding `+ Send` to the
return-position impl-trait of each `async fn`. It does NOT
add `Send` bounds to associated types. The `Error` associated
type already carries `Send + Sync + 'static`, which covers
direct error propagation. But if an implementor's `Error::
source()` chain transitively reaches a non-`Send` type, the
generated future may fail to be `Send` at the call site.
Implementors should verify their error chain is `Send` end-
to-end. A `static_assertions::assert_impl_all!(MyError: Send)`
test in each adapter crate catches this at compile time.

### `rizer-node-tokio` is a rewrite, not a port

`rizer-node` (today's `rizer-node-blocking` after rename) holds
its core state in `Rc<RefCell<NodeCore>>` (declared in the
`rizer-node-blocking` crate's `Node` struct), which makes `Node`
`!Send`
by design. The scope doc explicitly notes "cross-thread use is
the actor pattern via `NodeReplyHandle`."

`rizer-node-tokio` cannot simply implement the same surface
async. The ownership model has to change. Two viable shapes:

- **`Arc<Mutex<NodeCore>>`**: straight translation; every
  borrow_mut becomes a lock acquire. Contention on the drive
  loop's tight `poll`+update rhythm, but mechanically simple
  to reason about.
- **Actor pattern**: one task owns NodeCore exclusively; all
  public operations route through a command channel + oneshot
  reply. Higher per-op latency, no lock contention.

The right choice surfaces with the host-tier-1 buildout: we
need to know what API patterns host crates rely on before we
lock the Node's tokio shape. Per the sequencing in
`roadmap/new-crates-and-tiers.md`, host tier 1 lands on
`rizer-node-blocking` first; once the API surface is stable,
the tokio rewrite is designed against it.

This is a substantial-work decision, NOT mechanical
translation. The roadmap reflects this honestly.

### Workspace library deps

The following deps are accepted as workspace-standard:

- `tokio` (>= 1.40, multi-thread runtime default; consumers
  may opt into `current_thread` for single-threaded async).
  Used at adapter, pool, client, and node tiers.
- `tokio-rustls` -- TLS over tokio sockets.
- `bytes` -- buffer management.
- `futures-util` -- combinators (`FuturesUnordered`, etc.).
- `trait-variant` (>= 0.1) -- async trait machinery, sans-io
  tier. Requires Rust >= 1.75 for RPITIT support.
- `nix` -- POSIX wrappers, blocking adapter tier (ADR 0030).
- `crossbeam-channel` -- channels, blocking pool tier.

`mio` may arrive transitively via tokio. The ADR-0002 ban on
`mio` applies only at sans-io tiers; tokio's transitive `mio`
dep at adapter / pool tiers is permitted.

**Rust MSRV** moves to 1.75 minimum to support async fn in
traits via `trait-variant`. This was already the floor for
several recent capability-codec builds; the workspace toolchain pin
in `mise.toml` is updated accordingly.

`tracing` is permitted at pool tier and above. Foundation /
protocol / codec tiers do not log.

### `Send` bounds on the RPC and pool

Tokio's work-stealing pool requires task futures to be `Send`.
That implies:

- `Rpc` must be `Send` (it is, modulo confirming no `Rc`s
  sneaked in; verify during the buildout).
- Pool connector closures must be `Send + Sync + Fn`. The
  current blocking pool uses `Box<dyn FnMut + 'static>`; the
  tokio pool requires `Arc<dyn Fn + Send + Sync + 'static>`.
  The blocking pool gets bumped to the same shape for symmetry,
  paying nothing at runtime.

### Differential testing

`rizer-erldist-tokio` inherits the differential oracle of
`rizer-erldist` per ADR 0016 (adapter-crate oracle carve-out).
A direct envelope-equivalence test between the blocking and
tokio adapters is straightforward to add and worth doing once.

## Consequences

- ADR 0002's "common shapes -> outcomes" entry "Add tokio /
  async-std to a foundation or protocol crate -> decline" is
  re-narrowed to *foundation and protocol* tiers. Tokio at I/O
  adapter, pool, client, and node tiers is **permitted**.
- The "out of scope" / "out-of-domain" sections of every pool
  and client scope doc that calls out async runtimes as
  banned needs updating (see
  `updates/stewardship-and-scope-updates.md`).
- The pool tier doubles in crate count (blocking + tokio). The
  codec layer absorbs the blast of code that would otherwise
  duplicate (ADR 0029).
- The `Adapter` trait gains a `waker` method (ADR 0030). The
  `AsyncAdapter` trait is new but does not affect the existing
  blocking adapter.
- Performance budgets for pool crates are restated in their
  scope docs against realistic workloads (per-RPC latency
  under load, idle CPU draw, peer scale).

## Alternatives considered

- **Tokio-only, drop blocking**: rejected. The "I do not want
  to bring tokio in" consumer (analyser CLI, embedded tooling)
  is real. Blocking stays first-class.
- **Generic-over-runtime via a `Runtime` trait**: rejected. The
  function-color barrier (Rust's `fn` vs `async fn`) cannot be
  unified by a single trait that consumers consume idiomatically.
  Two traits (sync `Adapter` + async `AsyncAdapter`) are the
  right shape.
- **`mio`-based non-blocking adapter (option 3 from hand-off
  doc)**: rejected for both tiers. Tokio is the canonical
  high-perf answer; reinventing readiness-multiplexing is not
  worth it. The blocking adapter uses `select(2)` + waker (ADR
  0030) which is simpler than a `mio` integration would be.

## References

- ADR 0002 (sans-io foundation and protocol) -- superseded in
  part by this ADR for tier scoping.
- ADR 0029 (capability crate triplet) -- the crate-shape
  consequence.
- ADR 0030 (blocking pool design) -- the blocking-side
  performance story.
- ADR 0031 (host crates) -- the cluster-member consequence.
- ADR 0032 (naming convention) -- the workspace-wide rename.
- `docs/design/06-concurrency-direction.md` -- master strategy.
- `docs/design/07-concurrency-patterns.md` -- patterns for
  consumers.
