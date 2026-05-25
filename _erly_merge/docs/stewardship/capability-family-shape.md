# Capability-family buildout shape

Capability crates wrap one BEAM-side BIF / module / protocol
in a typed Rust surface that consumers can use without
hand-rolling RPC. Per ADR 0029 every capability ships as a
**triplet**: sans-io codec, blocking client, tokio client.
Per ADR 0032 these are named `rizer-X`, `rizer-X-blocking`,
`rizer-X-tokio`.

Most capabilities also ship a **host crate** for local
participation (`rizer-X-host-{blocking,tokio}`) when peer-side
code expects to be able to call us with `X`-protocol messages
(see ADR 0031). The host crates compose with `rizer-node-blocking`.

ADR 0005 requires a scope doc per crate. Capability crates are
repetitive enough that scope docs walking the same ground
drift from each other. This doc names the shape so each scope
doc starts from the same reference points. It is not a
template to copy verbatim: each crate has its own surface,
trust call, and out-of-scope cuts.

## What every capability-family scope doc declares

**Header.** Layer per `crates/xtask/src/main.rs::layer_map`:
- Codec (`rizer-X`): layer 4.
- Clients (`rizer-X-blocking`, `rizer-X-tokio`): layer 5.
- Host (`rizer-X-host-{blocking,tokio}`): layer 8.
`Peer-OTP:` line per `peer-otp-range.md`.

**What this crate is.** Three-paragraph shape:
1. The wrapped BIF / module / protocol on the BEAM side.
2. The static-output parser this pairs with (or "no static
   counterpart" for runtime-only queries).
3. The consumer profile (tool builder, network service author,
   cluster-member controller) -- who reaches for this crate.

**Wire-layer composition.** Every capability crate threads:
`rizer-symbols` (identity), `rizer-etf` (term), and either the
sync or async RPC + adapter chain. The codec lives between
the two clients, so the dep graph looks like:

```
rizer-X (codec)
  +-- rizer-symbols
  +-- rizer-etf
  +-- rizer-rpc

rizer-X-blocking
  +-- rizer-X
  +-- rizer-rpc-blocking
  +-- rizer-erldist-blocking (or rizer-erldist-tls-blocking)

rizer-X-tokio
  +-- rizer-X
  +-- rizer-rpc-tokio
  +-- rizer-erldist-tokio (or rizer-erldist-tls-tokio)
```

**Public API shape.** Two patterns hold across the family:

1. **Trigger-and-collect** (most queries + one-shot
   profilers). One call returns a typed result. Both
   `-blocking` and `-tokio` clients expose:
   - Blocking: `pub fn collect(&mut self, args) -> Result<Out, Err>`
   - Tokio: `pub async fn collect(&mut self, args) -> Result<Out, Err>`
   
   Examples: `rizer-msacc`, `rizer-instrument`,
   `rizer-process-info`, `rizer-system-info`, `rizer-pg`,
   `rizer-global`, `rizer-net-kernel`, `rizer-supervisor`,
   `rizer-app-runtime`, `rizer-persistent-term`, the one-shot
   profilers.

2. **Lifecycle-and-stream** (live tracing, live crash
   capture). A connection type owns the dist channel; a
   session type owns one operation's lifecycle. Sync session
   is `Iterator<Item = Result<Event, Error>>`; tokio session
   is `Stream<Item = Result<Event, Error>>`. `Drop` issues
   cleanup over the connection.
   Examples: `rizer-trace`, `rizer-crashdump-trigger`.

A scope doc declares which pattern its crate follows in the
*Crate-wide shape* section.

**Entry points.** Per ADR 0024 + 0025 + 0031, three
constructors per runtime variant:

1. **`connect(local, peer, cookie, options) -> XClient`**  -- 
   standalone Mode-A. The crate opens its own dist
   connection, fabricates `LocalCaller` identity, owns the
   adapter for the crate's lifetime. Simplest path; right
   for one-shot tools and CLI invocations.

2. **`with_adapter(adapter, rpc, peer_info) -> XClient`**  -- 
   caller-built adapter, fabricated identity. First-class
   entry point for non-default transports. A consumer that
   wants TLS hands in a `TlsDistConnection`
   (or its tokio equivalent); also the entry point for
   test mocks (`MockAdapter` / `MockAsyncAdapter`).

3. **`Node::start_X(...) -> XClient`** -- Node-bound identity,
   Node-owned adapter, per ADR 0025. Multiple capability
   clients on different families share one dist connection
   through the Node; identity is real (per ADR 0022) so
   peer-side `process_info`, IO routing, and reply
   correlation are honest. The entry point for multi-family
   operator tools and long-running services that participate
   as cluster peers.

The Node-bound entry point lives on the Node, NOT on the
capability client -- per ADR 0025's layer-rule reasoning (the
client is at layer 5; Node is at layer 7; client cannot
depend on Node upward). Both `rizer-node-blocking::Node` and
`rizer-node-tokio::Node` host `start_X` for the capability
clients they support; the fan-out is structural.

A scope doc's *Entry points* section names all three.

**Host crate composition (capabilities with `-host` siblings).**
A capability that also ships a host crate (peers can call OUR
implementation of X) follows a different layer rule: the host
crate is at layer 8, above Node, so it CAN depend on Node
directly. Its entry point is:

- **`XHost::with_node(&Node, options) -> XHost`**  -- 
  free function on the host's primary struct, takes a
  reference to the Node. The host registers itself into the
  Node's state (handler registration, name registration,
  group membership), and inherits the Node's runtime.

The asymmetry between capability clients (Node-bound entry
on Node) and host crates (entry on host crate) is by design:
clients use a peer-shared adapter from the Node; hosts
register themselves INTO the Node. Different ownership flow,
different pattern.

**Group-leader handling at connect time.** Most capability
crates need nothing here -- they target pure BIFs or pre-
existing gen_servers whose `group_leader()` was already set
when the peer node booted; rizer-rpc's `self_pid`-as-Gleader
default never propagates to anything that does IO. Crates
that DO need to bootstrap a real Gleader follow a single rule:

> **If the peer-side BIF chain spawns a process that
> outlives the rex worker AND that process later does
> `io:format/2` (no explicit `Fd`), the crate's `connect`
> MUST call `Rpc::set_default_gleader(Some(peer_user_pid))`
> with the peer-side `user` pid obtained via one
> `erlang:whereis(user)` RPC at session start.**

The eprof / fprof shape is the canonical case (the
`-blocking` clients carry the bootstrap). The two known
positive analogues that dodge the bug class -- `dbg` (because
it targets the registered atom `user` directly) and
`msacc:stats` (because it's pure BIF reads) -- are documented
in the relevant scope docs.

**Cleanup story.** Even trigger-and-collect crates issue
cleanup RPCs (e.g. `cprof:stop()` after `cprof:analyse()`).
The scope doc states what cleanup runs and on which
condition. Lifecycle-and-stream crates state the
guarantee class:
- *Best-effort on graceful exit* -- naive RPC pattern;
  covers Drop / panic / graceful shutdown.
- *Bounded-by-net-ticktime on hard kill* -- requires the
  linked-anchor pattern; declared deferred unless an
  unattended consumer earns it.
- *Auto-cleanup via session machinery* -- requires OTP 27+
  session-based APIs; declared deferred for the legacy path.

**Test strategy.**

- Unit tests for argument encoding (golden ETF blobs per
  documented arg shape). Tests live in the codec crate
  (`rizer-X`); both client crates inherit by importing the
  codec.
- Integration test against the mise-pinned OTP toolchain via
  `OtpFixture`. The `-blocking` and `-tokio` clients should
  produce byte-identical envelopes; an optional sibling-
  equivalence test compares the wire trace from both.
- No new oracle file per ADR 0016: capability clients
  inherit the codec's oracle.
- Per-error-variant unit tests for the typed error enum.
- Async-specific: cancellation-safety tests on each public
  `-tokio` method. Drop the future at each await point;
  verify state stays consistent.

**Trust model.** Same-access caveat from `trust-model.md`.
The remote node is one the consumer chose to connect to;
authentication is at the dist layer. RPC replies are typed-
error-mapped without panics. No defence against a hostile
peer.

## Out of scope, common to most capability clients

These show up over and over. Naming them once here keeps
each scope doc shorter:

- **Salsa.** ADR 0003.
- **Logging.** Foundation rule -- capability clients return
  data + errors, not log lines. Pool tier and host tier may
  log via `tracing`.
- **Multi-node fan-out.** Use `rizer-cluster` for membership
  and `rizer-dist-pool-{blocking,tokio}` for fan-out; one
  client instance per peer.
- **Embedded TLS.** The client does not embed TLS machinery.
  TLS is supported by handing a `TlsDistConnection` (or its
  tokio equivalent) to `with_adapter` per ADR 0024.
- **Cookie reading from disk.** Cookie value flows through
  `connect()`'s `cookie: &str` parameter; reading from disk
  is the consumer's job (or `rizer-cookie`).
- **Reconnection / backoff.** Same posture as the adapter
  tier; managed by the pool or by the consumer.
- **Active-mode TCP.** Passive reads + explicit polls
  (blocking) / awaits (tokio).

Crate-specific out-of-scope still belongs in the crate's
scope doc. This list is the floor, not a ceiling.

## BadRpc lifting: family-uniform top-level variant

Every capability client whose codec emits a `BadRpc` variant
exposes a top-level `BadRpc { call: &'static str, reason:
Box<Term> }` variant on its own client error enum. The
codec's `BadRpc` is NOT passed through as
`Codec(_::BadRpc { ... })`.

**Canonical shape** (`rizer-supervisor-blocking` is the
reference; same pattern applies to `-tokio`):

```rust
#[error("remote RPC error in {call}: {{badrpc, {reason:?}}}")]
BadRpc {
    call: &'static str,
    reason: Box<rizer_etf::Term>,
}
```

**Explicit `From<CodecError>` impl** (do NOT use `#[from]`
when the codec has `BadRpc` -- `#[from]` cannot lift a
variant, only tunnel the whole type):

```rust
impl From<CodecError> for XClientError {
    fn from(e: CodecError) -> Self {
        match e {
            CodecError::BadRpc { call, reason } => Self::BadRpc { call, reason },
            other => Self::Codec(other),
        }
    }
}
```

**Consumer reason.** OTP's `rpc:call/4` wraps any remote
crash or nodedown failure in a `{badrpc, Reason}` envelope at
the RPC tier, independent of the BIF family. Consumers that
want uniform retry logic across multiple capabilities (e.g.
"on any `BadRpc { reason: nodedown }`, wait and retry") need
a single match arm, not one per family.

**Crates with lifted `BadRpc` top-level** (verify against
the workspace at the time of this doc's apply):
`rizer-supervisor-blocking` and `-tokio` (canonical
reference), and every other capability client whose codec
has `BadRpc` detection. Codecs without `BadRpc` (runtime-
only queries that bypass `rpc:call/4`) have no `BadRpc` to
lift; their clients omit the variant.

## What this doc is not

Not a template. A scope doc that boilerplates these sections
without adapting them is failing ADR 0005. The shape exists
so each scope doc spends its length on the crate's *unique*
surface (recipe shape, collection-result type, BIF semantics,
error variants), not on re-deriving the cross-cutting
structure.

Not a relaxation of ADR 0005. Every capability crate still
ships a scope doc; the scope doc still walks the release-
readiness checklist; status flips to ready only on completion.
This stewardship note saves re-derivation, not work.