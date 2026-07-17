# 0035: Pluggable distribution transport (in-memory + byte-level faults)

Status: Proposed (awaiting review -- testing-experience pillar 2, slice 3; not
implemented)
Date: 2026-07-17

Relates to: ADR 0001 (layered architecture), ADR 0002 (sans-io where
applicable), `docs/design/testing-experience.md` pillar 2,
`docs/rust-interop/17-contract-review-2026-07.md` (the pluggable-transport
reservation this ADR is meant to fill).

This is a design proposal, not a ratified decision. It exists so the choice
below is made deliberately -- it changes a public production transport surface
and, in one option, a shared foundation repo (erly). It does not commit any
implementation.

## Context

Testing-experience pillar 2 (distribution fault injection) has landed two
slices, both fully test-capability-gated with zero production-transport change:

- Slice 1 -- connection-level partition / heal / sever, built on
  `DreamNode::disconnect_and_fanout` + `connect`.
- Slice 2 -- frame-level drop / reorder / duplicate, a `DreamNode`-side
  `LinkFaultController` consulted in `poll_all` on decoded events.

Two capabilities remain, and both are blocked on the same seam:

1. **A TCP-free in-memory transport** ("nothing touches real TCP") -- the
   prerequisite for pillar 4 deterministic simulation testing, and a large
   speed / hermeticity win for pillar 1.
2. **Byte-level wire corruption** -- corrupting raw distribution bytes, the MITM
   seam for security testing.

Both need raw distribution bytes with no socket underneath. Today they cannot be
reached without a cross-cutting change:

- DREAM's transport is a **closed public enum**,
  `dreamvm_distribution::DistTransport` (`Plain` / `Tls`), re-exported from
  `dreamvm-distribution/src/lib.rs`. Every frame crosses it, but it has exactly
  two arms and no trait.
- The raw socket lives one layer down in erly:
  `erly_erldist_tokio::DistConnection { socket: Option<TcpStream>, .. }` and
  `TlsDistConnection { tls_stream: Option<TlsStream<TcpStream>>, .. }` are
  **hard-wired to concrete stream types**
  (`erly-erldist-tokio/src/connection.rs:45`). Each implements erly's
  `AsyncAdapter` (send/poll) trait, which DREAM's enum wraps.
- erly's post-handshake `Connection` and its `Handshake` are already **sans-io**
  (bytes in, events/bytes out; ADR 0002); only the socket read/write is inlined
  in the tokio adapter.
- The landed API contract review
  (`docs/rust-interop/17-contract-review-2026-07.md`) reserves **no** transport
  trait, though testing-experience.md pillar 2 explicitly names one as owed and
  "co-designed with the API contract review's pluggable transports (TLS, mTLS,
  in-memory)". This seam is therefore greenfield: we define it, we do not inherit
  it.

The two capabilities also differ in tractability. An in-memory transport is a
clean win: erly's sans-io `Connection`/`Handshake` are transport-agnostic
already, so a non-socket byte pipe is a natural fit. Byte-level corruption is
inherently awkward regardless of the seam: corrupting bytes *below* the framing
makes erly see a malformed frame and fail the connection (realistic, but a blunt
instrument), and corrupting *within* a frame so it still decodes is much harder.
This ADR treats the in-memory transport as the primary driver and byte
corruption as a secondary, lower-value rider.

## Options

### Option A -- a new `DistTransport::InMemory` arm in dreamvm-distribution

Add a third arm to DREAM's transport enum that owns a `tokio::io::DuplexStream`
(an in-process byte pipe) and drives erly's sans-io `Connection` + `Handshake`
directly through a small DREAM-side I/O loop, mirroring what
`erly-erldist-tokio` does for `TcpStream`.

- No erly change: reuses erly's existing sans-io `Connection::feed_bytes` /
  `send` / `send_tick` and `Handshake::feed_bytes` (`HandshakeEvent::WriteBytes`).
- Byte corruption / drop / delay ride a thin wrapper around the `DuplexStream`
  read/write inside this arm.
- The arm is only constructible via the capability-gated test path; production
  boot never selects it.

Cost: it re-implements, in `dreamvm-distribution`, the I/O driver erly already
owns for TCP -- a second copy of the framing/tick/read-window drive loop. It
does **not** unify transports: `Plain` and `Tls` remain separate concrete arms,
and a future transport (QUIC, mTLS variant) is yet another arm. It is a
test-shaped escape hatch, not the reserved pluggable-transport trait; if Option B
lands later it subsumes and retires this arm (throwaway abstraction risk).

### Option B -- generalise erly's connection over `AsyncRead + AsyncWrite`

Make `erly_erldist_tokio::DistConnection` (and the handshake driver) generic over
the stream type -- `DistConnection<S: AsyncRead + AsyncWrite + Unpin + Send>` (or
a boxed `dyn`) -- instead of a concrete `TcpStream`. Then:

- `TcpStream` (plain), `TlsStream<TcpStream>` (TLS/mTLS), `DuplexStream`
  (in-memory), and any fault-injecting or recording wrapper are all just `S`.
- DREAM's `DistTransport` enum collapses: `Plain` and `Tls` become one generic
  connection parameterised by the stream, and `InMemory` is the same type over a
  duplex pipe. This is the actual pluggable-transport trait the contract review
  is meant to reserve, and it simplifies rather than grows the surface.
- The I/O driver is written once, in erly, where it already lives.

Cost: it changes erly's **public** transport types, and erly is a shared
foundation path-dependency. Per the erly-pool discipline
(`docs/crates` + established practice), erly changes are made in an erly worktree
and merged erly-first, then dreamvm follows -- this is a coordinated two-repo
increment, not a dreamvm-only one. The generic parameter ripples through
`erly-erldist-tokio` (listener, handshake, connection, the `AsyncAdapter` impl)
and through `dreamvm-distribution`'s `DistTransport` / `DistListenerHandle`. TLS
stays a concrete `S = TlsStream<TcpStream>` instantiation, so no TLS behaviour
changes; it is only re-expressed through the generic.

## Tradeoffs

| Axis | Option A (DistTransport arm) | Option B (generic erly connection) |
| --- | --- | --- |
| Repos touched | dreamvm only | erly + dreamvm (merge erly-first) |
| Public surface | +1 enum arm (production crate) | erly transport types generic; DREAM enum simplifies |
| Duplicated I/O driver | yes (second copy in DREAM) | no (one driver in erly) |
| Unlocks in-memory transport | yes | yes |
| Unlocks byte corruption | yes (duplex wrapper) | yes (stream wrapper) |
| Is the reserved pluggable-transport trait | no (test escape hatch) | yes (TLS/mTLS/in-memory unified) |
| Throwaway risk | high (B subsumes it) | none (this is the endpoint) |
| Size / coordination | smaller, single-repo | larger, cross-repo |

## Interaction with the contract review

testing-experience.md pillar 2 says the fault hook and the pluggable transports
(TLS, mTLS, in-memory) are "the same seam ... design them together". Option B
**is** that seam: one generic connection type is simultaneously the TLS/mTLS
carrier, the in-memory transport, and the fault/record wrapper host. Option A
satisfies neither the reservation nor the TLS/mTLS unification; it only buys the
in-memory pipe behind a test gate. If we adopt B, ADR 0007's eventual 1.0 API
review inherits a single transport abstraction rather than an enum plus a
test-only arm.

## Recommendation

Adopt **Option B**, executed as its own coordinated erly-first increment, and
record the transport trait in the contract review at that time so the
reservation testing-experience.md already promises is actually filled. B is the
endpoint: it unifies plain / TLS / mTLS / in-memory under one abstraction,
writes the I/O driver once where it belongs, and is the reserved
pluggable-transport trait rather than a second, throwaway one.

Take **Option A only** if a TCP-free in-memory transport is needed before B can
be scheduled (e.g. pillar 4 DST work starts first) and the erly coordination
cannot land in time -- and if so, build it knowing B will retire it, keeping the
arm's surface minimal and clearly test-only.

Byte-level corruption should not drive this decision: it is low-value relative to
its awkwardness and rides whichever seam lands. The in-memory transport is the
real prize, and it is B's cleanest deliverable.

Decision owner: the API-contract / cross-repo call is the team lead's, likely
looping the erly maintainer given B's erly surface change. This ADR moves to
Accepted (or is superseded) once that call is made.
