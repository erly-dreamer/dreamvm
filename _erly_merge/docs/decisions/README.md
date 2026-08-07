# Architecture Decision Records

ADRs capture load-bearing decisions with their context and
consequences. They are dated and superseded by replacement files,
never silently rewritten. If you disagree with an ADR, write a new
one that links the old.

## Index

- [0001](0001-layered-architecture.md) -- Layered architecture,
  enforced by `xtask check-layers`.
- [0002](0002-sans-io-foundation.md) -- Sans-io for protocol
  crates; runtime choice at the application layer.
- [0003](0003-salsa-opt-in.md) -- Salsa is opt-in via adapter
  crates, not a foundation requirement.
- [0004](0004-identity-types-live-once.md) -- Atoms, module refs,
  and term ids live in `erly-symbols`.
- [0005](0005-per-crate-scope-docs.md) -- Every crate has a scope
  doc declaring what it covers, what it does not, and what "done"
  looks like.
- [0006](0006-naming-and-prefix.md) -- All crates use the `erly-`
  prefix; module paths inside a crate do not.
- [0007](0007-versioning-and-stability.md) -- Per-crate versioning,
  pre-/post-1.0 contracts, MSRV-as-minor, foundation vs application
  stability asymmetry, publication trigger.
- [0008](0008-differential-testing-and-oracles.md) -- Differential
  testing via committed oracle files; xtask-driven oracle generation;
  oracle-backed tests as the day-to-day discipline for format and
  protocol crates.
- [0009](0009-same-layer-dags.md) -- Amends ADR 0001's sibling
  rule: same-layer DAGs are allowed; only upward deps are
  forbidden. Cargo already prevents cycles.
- [0010](0010-view-crate-oracle-inheritance.md) -- Amends
  ADR 0008. View crates inherit their oracle from upstream
  format/protocol crates when their logic is structural
  selection over already-validated inputs; they own an oracle
  when they perform domain-specific interpretation with
  format-decoder-equivalent bias risk.
- [0011](0011-consolidation-sweep-enumeration.md) -- Amends
  ADR 0004. Consolidation sweeps enumerate every crate with
  a local copy, not just the crates the sweep happens to be
  touching for other reasons. Partial sweeps are not allowed.
- [0012](0012-accept-creation-zero.md) -- Amends ADR 0004.
  Identity-type constructors (`Pid::new`, `Port::new`,
  `Ref::new`) accept `creation = 0`; OTP emits it
  deliberately for local-encoding fast paths and
  non-distributed nodes, so decoders must accept it.
- [0013](0013-hash-crate-adoption.md) -- Workspace consensus
  for hash crates: `md-5` (already in use by `erly-erldist`)
  for MD5; `sha1` / `sha2` from RustCrypto when SHA surfaces;
  `blake3` for internal caching; `ring` declined. Includes
  the selection rule for new use sites.
- [0014](0014-serde-adoption.md) -- Workspace consensus for
  serde derives on public types: optional `serde` feature per
  crate (off by default), `try_from` deserialize for types
  with construction invariants, no adapter crates for
  serializer choices. Selection rule for which crates adopt
  and how validation is preserved.
- [0015](0015-deferred-benchmarks-at-v0.1.md) -- Criterion
  benchmarks are not required for v0.1 readiness when the
  deferral has an engineering reason that names the trigger.
  Three shapes for the `Benchmarks:` field of a scope doc:
  cold-path "don't be embarrassing", hot-path-deferred-with-
  trigger, or measured. Trigger discipline is what
  distinguishes principled deferral from "we forgot."
- [0016](0016-adapter-crate-oracle-carve-out.md) -- Amends
  ADR 0008. Adapter crates that thread bytes through an
  already-oracle-backed sans-io decoder inherit the oracle
  discipline; they own an oracle when they introduce their
  own wire format or behavioural divergence from upstream.
  Promotes a pattern that lived in scope-doc precedent and a
  roadmap note into the durable record.
- [0017](0017-phase-9.5-sans-io-live-split.md) -- Phase-9.5
  BIF-query wrappers ship as a sans-io codec crate plus a
  `-blocking` sibling that adds the I/O drive loop. Preserves the
  sans-io property of consumers (e.g. `erly-cluster`) by
  construction at the dep-graph level rather than by feature
  flag. Mirrors the `erly-erldist` / `erly-erldist-blocking`
  split. In scope: BIF-query wrappers whose codec serves a
  sans-io consumer; out of scope: lifecycle-oriented `-blocking`
  crates (`erly-trace-blocking`, `erly-msacc-blocking`, etc.).
- [0018](0018-probe-convention.md) -- Every file-reading crate
  exports `pub fn probe(bytes: &[u8]) -> bool`. Bounded byte
  inspection only; no full parse. Mutual exclusion within
  format families is a discipline rule enforced by cross-fixture
  tests. ETF-family disambiguation uses raw tag-byte inspection,
  not the full ETF decoder. Op-framed family (fprof /
  trace-events) decodes one frame header; their probes are
  mutually exclusive by tuple-arity check.
- [0019](0019-canonical-mfa-identity-type.md) -- Applies ADR
  0011's consolidation discipline to the MFA identity type.
  Defines `erly_symbols::Mfa { module, function, arity: u32 }`
  as the single canonical MFA triple; collapses five duplicate
  crate-local definitions (`FprofMfa`, `EprofMfa`, `CprofMfa`,
  `erly-trace-events::Mfa`, `erly-process-info::Mfa`) into
  `pub use` aliases. `MfaArgs` stays in `erly-trace-events`;
  boot-script and crashdump MFA shapes are out of domain.
- [0020](0020-streaming-resync-iterators.md) -- Streaming resync
  iterators for binary-framed trace crates (`erly-trace-events`,
  `erly-fprof`). Three-variant `StreamItem<E>` enum; byte-level
  resync scanner on framing loss; convenience eager APIs unchanged;
  async composition remains the caller's concern.
- [0021](0021-erly-dialect-crate.md) -- New `erly-dialect` crate
  at layer 3 consolidates language-dialect rendering (Erlang,
  Elixir, Gleam). `Dialect` is a `Copy` enum; formatter methods
  live on the enum and return `impl Display + '_` wrappers; per-call
  `local_node` for Pid / Port / Ref; term depth cap 10 (**reversed
  2026-07-31** -- unbounded via heap frames, `term_limited` for the
  `~P` case); foundation
  types unchanged.
- [0022](0022-client-crate-identity-fabricated-vs-node-bound.md) --
  Client-style crates that synthesise caller identity expose two
  constructors: standalone (fabricates pid; current shape) and
  Node-bound (borrows a real pid from a hosting `erly-node-blocking`'s
  `ProcessRegistry`). The split lets Mode-A initiator-only consumers
  stay cheap while Mode-B/C node-hosted consumers get honest reply
  routing and IO Gleader semantics.
- [0023](0023-consumer-controlled-deferred-replies.md) --
  erly-node-blocking owns no executor; consumer-controlled deferred
  replies let callers handle spawn requests on their own thread or
  pool. The original `SpawnHandler` / `NodeReplyHandle` mechanism was
  superseded by ADR 0035's event model (drivers feed
  `SubstrateEvent::SpawnRequest`; `reply_spawn_request` is a substrate
  op); the principle stands. `SystemMessageHandler` / `GlobalHandler`
  stay synchronous (protocol-level reasons).
- [0024](0024-with-node-as-multi-family-adapter-sharing.md) --
  `Node::start_X` is the canonical Node-bound entry point for
  `-blocking` clients (ADR 0025 moved the constructor from the client
  crate to Node; ADR 0032 renamed `-live` to `-blocking`). Closes
  ADR 0017's deferred question (lines 292-296). The three
  entry points map to three consumer profiles: `connect` for
  standalone Mode-A, `with_adapter` for non-default transports
  (TLS, bespoke), `Node::start_X` for Node-hosted multi-family use.
- [0025](0025-node-owned-node-bound-constructors.md) --
  Amends ADR 0024's `with_node` placement. The Node-bound
  constructor for every client-style crate lives on
  `erly-node-blocking` as `Node::start_X` (one method per family),
  not on the client crate as `XLive::with_node(&Node)`.
  Resolves the layer-rule conflict (client crates at layer
  4-5 cannot import `erly-node-blocking` at layer 7) by hosting the
  Node-bound surface where its dependencies fit. Rejects
  feature-gated dep (Cargo cycle + layer rule) and sibling
  `erly-X-blocking-node` adapter crates (shapeless-new-crates
  non-goal).
- [0026](0026-closed-event-carries-nodedown-reason.md) --
  `DistEvent::Closed` carries an OTP-`nodedown_reason`-faithful
  `NodeDownReason` (`ConnectionClosed` / `NetTickTimeout` /
  `SendNetTickFailed`) so consumers learn *why* a link went down
  at event time without a second poll, and the pool maps it onto
  `PeerDownReason` faithfully (a missed-tick close is now
  `PeerNotResponding`, not generic `Closed`). Scoped to NOT
  collapse the per-shape `DistBlockingError` post-handshake
  variants (they carry typed sources used outside closure) nor
  thread the reason through `erly-rpc` to the `-live` wrappers'
  `NodeDown` (deep ripple, marginal value).
- [0027](0027-set-theoretic-type-lattice.md) -- `erly-types` is a
  sans-io, salsa-free set-theoretic type lattice (Castagna-lineage BDD
  encoding) implemented as a self-contained BDD manager: `Type` is a
  `Copy` arena index into an explicitly-passed `TypeCtx` (unique-table +
  computed-table behind interior mutability), identity from
  `erly-symbols`, ops as free functions. Ports a BDD lattice algorithm
  (replacing salsa interning with the arena) for both ADR
  0003 compliance and hot-path performance. Stdlib signatures split into
  `erly-types-stdlib`. No ADR-0008 oracle (not an OTP format);
  correctness via lattice-law property tests. Resolves roadmap open
  question #2.
- [0028](0028-async-runtime-strategy.md) -- Tokio is first-
  class at the I/O adapter, pool, client, and node tiers;
  sans-io stays at foundation, protocol, and capability
  codec tiers (narrowing ADR 0002). The `Adapter` trait
  gains a sibling `AsyncAdapter` via `trait-variant`.
  `erly-node-tokio` is a rewrite, not a port. MSRV 1.75
  (superseded by ADR 0033: now 1.88).
- [0029](0029-capability-crate-triplet.md) -- Every
  capability ships as three crates: sans-io codec
  (`erly-X`), blocking client (`erly-X-blocking`), tokio
  client (`erly-X-tokio`). Broadens ADR 0017 workspace-wide.
- [0030](0030-blocking-pool-design.md) -- The `Adapter`
  trait gains a `Waker` associated type. Blocking pool runs
  one worker thread per peer; coordinator wakes workers via
  the adapter waker. Idle pool draws zero userspace CPU.
- [0031](0031-host-crates-local-participation.md) -- Local
  protocol participation lives in `-host` crates
  (`erly-pg-host-{blocking,tokio}` etc.). Layer 8. Hosts
  use `with_node(&Node, ...)`; capability clients use
  `Node::start_X` per ADR 0025.
- [0032](0032-naming-convention.md) -- Adapter-suffix
  everywhere: `erly-X` (sans-io codec), `erly-X-blocking`,
  `erly-X-tokio`, `erly-X-host-{blocking,tokio}`. The
  `-live` suffix is retired.
- [0033](0033-msrv-1.85-for-edition-2024.md) -- Supersedes
  ADR 0028's MSRV. Workspace MSRV bumps to 1.85 to match
  the edition-2024 floor; the previous 1.75 was inconsistent
  with `edition = "2024"`. ADR 0028's RPITIT motivation is
  still satisfied (1.85 >> 1.75). **Amended 2026-05-30:** floor
  raised again to 1.88 -- the workspace uses let-chains
  pervasively (stable in 1.88), so 1.85 was itself inaccurate.
- [0034](0034-node-substrate-seam.md) -- Amends ADR 0031. The
  OTP-service host logic becomes generic over a `NodeSubstrate`
  trait (sans-io applied to the process substrate: non-blocking
  ops only, all waiting driver-supplied) rather than bound to
  concrete `erly-node`. One sync trait serves
  `erly-node-blocking`, `erly-node-tokio`, and a BYO cooperative
  scheduler . New trait crate `erly-node-substrate`;
  Wave-5 prerequisite + de-risking spike.
- [0035](0035-inbound-spawn-request-seam.md) -- Follows ADR 0034.
  The inbound `SPAWN_REQUEST` sub-protocol crosses the seam as an
  event: spawn value types lifted to `erly-node-substrate`,
  `SubstrateEvent::SpawnRequest` + `reply_spawn_request` op,
  `erly-node-blocking`'s synchronous `SpawnHandler` install
  replaced by the event model (public `SpawnHandler` /
  `SpawnDecision` / `NodeConfig::spawn_handler` removed).
  Retrofits `erly-erpc-host-blocking`. **Amended 2026-06-12:**
  `reply_spawn_request` carries a `requester: &Pid` (OTP
  `DOP_SPAWN_REPLY` `To`, `request.from`), unrecoverable from the
  ref alone, so a stash-free foreign substrate can route the reply.
- [0036](0036-host-crate-oracle-carve-out.md) -- Amends ADR 0008
  for host crates (parallel to ADR 0010 for view crates and ADR
  0016 for adapter crates). Host crates that answer OTP wire
  requests defer their differential oracle with the
  real-OTP-as-client harness as the trigger; interim pinning via
  `StubSubstrate` + bridge integration + codec round-trip.
  Exemplars: code-host-core, file-host-core,
  supervisor-host-core. Pg-host-core "owns" (oracle built);
  global-host-core "N/A" (HashMap state).
- [0037](0037-dist-rtt-residual-is-scheduling.md) -- No `io_uring`
  socket backend for `erly-erldist-tokio`. A socket backend cannot
  reach the scheduler share of a small-message round trip, and
  neither available implementation route preserves the
  `AsyncRead + AsyncWrite` transport seam, so the >=20% criterion
  in dreamvm's ADR 0009 is unreachable. Discharges the ADR 0015
  benchmark deferral for this crate. **Amended by ADR 0038:** the
  decomposition that priced the scheduler share at ~58% measured
  `Runtime::block_on` placement, not the multi-thread scheduler.
- [0038](0038-dist-rtt-scheduler-share-is-block-on.md) -- Amends
  ADR 0037. Driving a dist connection from `Runtime::block_on` on
  a multi-thread runtime polls the future on a non-worker thread
  that never owns the I/O driver, so every readiness event is a
  cross-thread handoff: 1.93 voluntary parks per round trip. The
  same future spawned on the same runtime is 58.8% faster with
  zero parks, and lands within 10% of a current-thread runtime
  (18% over a veth pair, 0.2-0.7% once netem adds wire latency).
  The lever is driver *placement*, not runtime flavour. Declines
  `erly-erldist-tokio-local` on performance grounds and declines a
  bounded spin-before-park; upholds ADR 0037's `io_uring` decline
  on its implementation-route argument.

### Toolchain versioning (2026-08)

- [0039](0039-version-stamp-and-peer-matrix.md) -- Two-tier version
  validation: keep ADR 0008's committed canonical oracles as the
  deterministic gate, add a deferred live-differential matrix tier for
  peer versions, and make `otp-matrix.toml` the single version manifest
  enforced by `cargo xtask check-otp-matrix`. Motivated by the
  OTP/Elixir/Gleam bumps where a stale `PINNED_ERTS_VERSION` silently
  caused an apparent io_lib divergence and a version-string sweep
  required manual policing.

### Concurrency direction (2026-05)

The five ADRs that introduced first-class tokio support and
the capability-triplet workspace shape:

- ADR 0028 (async runtime strategy)
- ADR 0029 (capability triplet)
- ADR 0030 (blocking pool design)
- ADR 0031 (host crates)
- ADR 0032 (naming convention)

Master design doc: `docs/design/06-concurrency-direction.md`.

## Format

Each ADR follows:

```
# NNNN: Title

Status: Accepted | Superseded by NNNN | Deprecated
Date: YYYY-MM-DD

## Context

What forces are at play. What we know. What we have considered.

## Decision

The decision in plain language. One paragraph if possible.

## Consequences

What this gains, what it costs, what it forecloses. Be honest
about tradeoffs.
```
