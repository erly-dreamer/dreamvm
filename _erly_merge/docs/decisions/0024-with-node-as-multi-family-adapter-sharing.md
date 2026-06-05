# 0024: `with_node` as the multi-family adapter-sharing entry point

Status: Accepted (constructor placement amended by ADR 0025: the Node-bound
entry point moved to `Node::start_X` on `erly-node-blocking`)
Date: 2026-05-19

## Context

ADR 0017 split each phase-9.5 BIF wrapper into a sans-io codec
crate and a `-live` sibling. The `-live` sibling owns a
connection-driving client. The standard constructor shape on
each `-live` client today is:

- `XLive::connect(local, peer, cookie, options) -> XLive` --
  opens its own `erly-erldist-blocking` connection, fabricates
  `LocalCaller` identity, owns the adapter for the lifetime of
  the client.
- `XLive::with_adapter(adapter, rpc, peer_info) -> XLive` --
  takes ownership of a caller-built adapter. Originally
  scope-doc-framed as a test / escape hatch.

This shape is correct for the consumer profile each `-live`
crate was written against: a tool that wants typed access to one
BIF family, opens one connection, drops it when done. Mode-A
standalone in ADR 0022's terms.

ADR 0017's *Consequences* section (this repo's
`docs/decisions/0017-phase-9.5-sans-io-live-split.md`, lines
292-296) explicitly deferred the broader question:

> Does not pre-decide what `erly-cluster`'s Session does when
> an application wants to drive multi-BIF round trips through a
> single connection... a unified ergonomics surface that drove
> `XLive` clients per family is a separate question and not
> earned at this point.

The forcing function has now arrived. The `erly-node` operator
tool (a downstream consumer of this project) needs to
issue RPCs across many BIF families against the same remote BEAM
peer: process_info, system_info, supervisor, sys, app_runtime,
net_kernel, global, pg, persistent_term, plus port-info / code /
file once the wishlist sweep lands. The tool's current option
under the existing constructors is to open N dist connections
per peer, one per live-crate family. That works but is wasteful:
each connection is a separate EPMD-registered hidden node from
the peer's perspective, with its own handshake, its own
tick keepalive, its own per-connection peer-side resource cost,
and its own log line in the peer's `error_logger`. Multiplied
across the cluster the operator is monitoring, the cost is
noticeable.

The wish (a multi-family RPC wishlist entry from a downstream
operator tool) is a way to share one dist connection across `XLive`
clients from
multiple BIF families. Three candidate shapes were named:

1. **Borrow-based Client.** `XLive::new(&mut Rpc, &mut Adapter)`
   returning a thin view that can be created and dropped freely.
   Cleanest on the type-system axis but couples client lifetime
   to whatever owns the adapter; standalone consumers (no shared
   adapter) end up paying for plumbing they do not use.
2. **`into_parts` move method.** `Client::into_parts(self) ->
   (A, Rpc, PeerInfo)` so the consumer can move the adapter
   between client wrappers. Minimum viable change; awkward call
   site (every family boundary becomes a destructure-rebuild
   pair); does not solve the standalone case.
3. **`LiveSession` umbrella crate.** A new crate that borrows
   `(&mut Rpc, &mut Adapter)` once and exposes typed methods
   for every family. Largest API surface; re-exports the
   universe and fights ADR 0017's whole point of focused
   per-family crates.

The fourth shape -- the one that aligns with everything else
this project has committed to -- is to recognise that ADR 0022
has already laid the groundwork. ADR 0022 introduced
**`with_node`** as the second constructor on each client-style
crate: a Node-bound entry point that allocates a real local pid
from `erly-node-blocking`'s `ProcessRegistry` and binds the client to
that pid for identity purposes. The pattern was framed as
solving the *identity* problem -- the fabricated pid is honest
only when no Node is running; with a Node, peer-side
`process_info`, IO routing, and reply correlation become real.

The same constructor is the natural seat for *adapter sharing*.
A `Node` already owns the dist channel (it accepts inbound
connections, drives outbound ones, runs the acceptor and tick
loops). Each `XLive::with_node(&Node)` can borrow the Node's
adapter for the duration of the client. The Node-bound
constructor was *additive* to standalone in ADR 0022, and the
adapter-sharing extension is additive to identity binding: a
single constructor shape carries both Node-hosted properties
together.

This ADR makes that the documented direction.

## Decision

**`Node::start_X` is the canonical multi-family Node-bound entry
point for phase-9.5 `-blocking` clients.** (Note: this ADR
originally named `XLive::with_node(&Node)` as the entry point;
ADR 0025 moved the constructor onto `Node` to resolve the layer
rule, and ADR 0032 renamed `-live` to `-blocking`.) The
existing `connect` and `with_adapter` constructors stay on the
client crate; their roles narrow to specific consumer profiles.

The three entry points and their domains:

1. **`XLive::connect(local, peer, cookie, options) -> XLive`**
   -- standalone Mode-A consumer, no Node, no shared connection.
   Opens its own `erly-erldist-blocking` connection,
   fabricates `LocalCaller` identity, owns the adapter. The
   simplest path; consumers that want one BIF family from one
   peer keep using this and pay nothing.

2. **`XLive::with_adapter(adapter, rpc, peer_info) -> XLive`**
   -- caller-built adapter, fabricated identity. The shape
   ADR 0017 originally framed as a test / escape hatch. Per
   the capability-family-shape doc pass that lands alongside this
   ADR (motivated by a TLS-capable-connect wishlist entry from a
   downstream operator tool), the documented
   role widens: this is also the first-class entry point for
   non-default transports. A consumer that wants TLS dist
   builds a `erly_erldist_tls_blocking::TlsDistConnection`
   and hands it to `XLive::with_adapter`. TLS does *not* live
   inside the `-live` crate; the `Adapter` trait at the
   sans-io tier is the seam.

3. **`XLive::with_node(&Node) -> XLive` (and the family of
   per-crate signatures matching its needs)** -- Node-bound,
   Node-owned adapter. The Node holds a single dist connection
   to the peer; each `with_node` call borrows the adapter for
   the duration of its work. Multiple `XLive` clients from
   different BIF families can be created and dropped against
   the same Node without opening additional connections.
   Identity is real (per ADR 0022): the pid the client uses is
   registered in the Node's `ProcessRegistry` and has a real
   mailbox.

The three entry points serve three distinct consumer profiles
without compromising any of them. Standalone consumers ignore
Node entirely. Test / TLS / bespoke-transport consumers use
`with_adapter`. Multi-family operator tools and long-running
Rust-side services use `with_node`.

### Scope

This ADR governs phase-9.5 `-blocking` clients covered by ADR 0017
(trigger-and-collect and lifecycle-style BIF-query clients). It
applies uniformly to:

- All existing `-blocking` crates: `erly-process-info-blocking`,
  `erly-system-info-blocking`, `erly-app-runtime-blocking`,
  `erly-pg-blocking`, `erly-global-blocking`,
  `erly-net-kernel-blocking`, `erly-supervisor-blocking`,
  `erly-persistent-term-blocking`, `erly-sys-blocking`,
  `erly-cprof-blocking`, `erly-eprof-blocking`, `erly-fprof-blocking`,
  `erly-msacc-blocking`, `erly-instrument-blocking`,
  `erly-trace-blocking`.
- New `-blocking` crates landing in the tool-builder wishlist
  sweep: `erly-port-info-blocking`, `erly-code-blocking`,
  `erly-file-blocking`.
- `erly-cluster`'s `Session<'a, A>` already follows a
  borrow-based shape (`Session::new(&mut Rpc, &mut Adapter)`);
  it is not a `-blocking` client and falls outside this ADR's
  surface, but the `Session`-on-`Node` ergonomics surface
  ADR 0017 deferred can be revisited with the `with_node`
  pattern in mind.

This ADR does not introduce a `LiveSession` umbrella crate.
Each `-live` crate remains a focused per-family wrapper. The
"unified ergonomics surface" ADR 0017 deferred is achieved
through the shared Node, not through a new umbrella crate.

### Implementation sequencing

The implementation lands in two phases tied to the erly-node-blocking
crate's status:

1. **New `-blocking` crates ship with `connect` + `with_adapter`
   immediately.** Their scope docs declare all three entry
   points in the *Entry points* section, marking `with_node`
   per ADR 0022's convention (`// requires erly-node-blocking; lands
   when first Node-hosted consumer materialises`). The
   tool-builder wishlist sweep does not pre-empt Wave 4 of the
   foundation buildout for this.

2. **`with_node` constructors land in a sweep across all
   `-blocking` crates** once Wave 4 ships `erly-node-blocking` with
   `Rpc::with_node` (per ADR 0022) and the Node-side
   adapter-borrow primitive. The exact shape of the borrow
   primitive (whether the Node exposes a `&mut Adapter`
   borrow, a `Rc`/`Arc` over an internal `RefCell`, or a
   typed handle that derefs to the adapter) is settled during
   the erly-node-blocking buildout, not pre-decided here.

   Existing `-blocking` crates pre-1.0; the constructor addition
   is additive. No backcompat concerns; no version bumps.

## Consequences

- **Three entry points, three profiles, no overlap of intent.**
  The reader of a `-blocking` client crate's scope doc and
  `Cargo.toml` gets a clear answer to "which constructor matches
  my deployment shape" without spelunking through ADRs.
  `with_adapter`'s scope-doc framing changes from "escape
  hatch" to "first-class for non-default transports."
  `Node::start_X` becomes the explicit answer to "I have a real
  Node; how do I share its connection."

- **The `Adapter` trait stays at the sans-io tier.** TLS
  remains out-of-scope for embedding inside `-blocking` client
  crates per `capability-family-shape.md`. The seam between
  transport choice and the blocking client lives at the `Adapter`
  trait, where ADR 0017 placed it.

- **No new umbrella crate.** The "unified ergonomics surface"
  ADR 0017 deferred is achieved through the Node (already a
  planned crate per Wave 4), not through a new
  `erly-blocking-session` crate. Each `-blocking` client crate
  stays focused per ADR 0017's discipline.

- **Standalone consumers pay nothing.** `connect` stays the
  simplest path. Mode-A tools that want one family from one
  peer continue to use `connect` and do not depend transitively
  on `erly-node-blocking` (layer 7). The layer rule decides at
  implementation time whether `with_node` lives in a module
  gated by a `node` feature, in a sibling `erly-X-blocking-node`
  crate, or behind a transitive dep that the layer-checker
  permits.

- **The downstream operator tool's multi-family RPC wishlist entry
  closes when Wave 4 lands.** Until then, the tool uses
  `with_adapter` plus an
  externally constructed adapter for the single-connection
  case (the documented escape hatch from ADR 0017), or accepts
  N connections per session as the explicit cost. The wishlist
  doc rewrite at the end of the sweep captures this trade-off.

- **Scope-doc obligation.** Every `-blocking` client crate's scope
  doc carries an *Entry points* section that names all three
  constructors. The section makes the consumer-profile-to-
  constructor mapping explicit. New `-blocking` crates in the
  wishlist sweep ship the section from day one. Existing
  `-blocking` crates add the section in the Wave 4 sweep that
  introduces `Node::start_X`.

- **`erly-cluster`'s `Session` ergonomics question is no
  longer load-bearing here.** ADR 0017 lines 292-296 paired
  the "shared adapter across `XLive`" question with the
  "Session on Node" question; the answer to the first does
  not require resolving the second. `erly-cluster::Session`
  stays borrow-based; whether a future Node-aware Session
  ergonomics layer earns its place is a separate decision.

## Alternatives considered and rejected

- **Borrow-based `Client::new(&mut Rpc, &mut Adapter)` as the
  only multi-family path.** Cleanest on the type-system axis;
  worst on the consumer-profile axis. The standalone case
  (Mode-A initiator-only, no Node) ends up wrapping a
  fabricated `Adapter` in glue every time. `with_node`
  matches the actual ownership structure of the deployment
  it targets without leaking into deployments that do not.

- **`into_parts` move method as the multi-family path.** Each
  family-boundary call site becomes a destructure-rebuild
  pair; readability cost compounds at every multi-family
  call. The Node-bound shape moves the ownership story up one
  level so the call site stays clean.

- **`LiveSession` umbrella crate that re-exports each
  family.** Largest API surface and re-exports the universe.
  Fights ADR 0017's whole point: each `-blocking` client crate is
  focused; the umbrella defeats that focus at the import
  layer. The Node achieves the same ergonomic outcome
  through a single crate that already had a reason to exist.

- **Adding `with_node` only to a subset of `-blocking` clients.**
  Considered briefly (only the crates the erly-node tool
  uses today). Rejected: the pattern is uniform and the
  scope-doc framing is uniform. Selective rollout means
  future `-blocking` client crates need to re-derive the question
  each time a new consumer surfaces.

- **Hiding the standalone constructor.** Considered as the
  "right design wins, no backcompat" version that recasts
  `with_node` as the canonical shape. Rejected because the
  standalone case is genuinely simpler and remains the right
  shape for many consumers (one-shot tools, CLI invocations,
  ad-hoc scripts). The two profiles are not "feature flag vs
  not"; they are distinct deployment shapes per ADR 0022.

## References

- **ADR 0017** -- the phase-9.5 sans-io / -live split that
  deferred this question (lines 292-296).
- **ADR 0022** -- introduced `with_node` for client-crate
  identity; this ADR extends its load-bearing role to adapter
  sharing.
- **ADR 0023** -- consumer-controlled deferred replies for
  `SpawnHandler`; orthogonal but in the same Node-design
  family.
- **`docs/stewardship/capability-family-shape.md`** -- the shape
  every `-blocking` client crate follows. Gains an *Entry points*
  reference and a `with_adapter`-for-TLS clarification in the
  capability-family-shape doc pass that lands alongside this ADR.
- **`docs/crates/erly-node-blocking.md`** -- the Node scope doc;
  carries the `ProcessRegistry::allocate_client_pid()` and
  adapter-borrow primitives this ADR builds on.
- **The downstream operator toolkit's upstream wishlist** -- contains
  the multi-family RPC need that drove this ADR.
