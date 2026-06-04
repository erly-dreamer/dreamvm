# 0022: Client-crate identity: fabricated vs Node-bound

Status: Accepted
Date: 2026-05-16

## Context

Client-style crates that initiate dist traffic on behalf of a
Rust caller -- `erly-rpc` today; future phase-9.5 wrappers
that own their own initiator-side state machines -- need a
"caller identity" to stamp on outbound messages: a `Pid` for
the `from` slot of `RegSend` / `Send`, a `LocalCaller { node,
creation }` to seed synthesised `Reference` values, and (for
`erpc:call`-shaped traffic) a `group_leader` to advertise to
the spawned worker. The peer-side process uses these to route
its reply back; for some message families the values are
correlation-only, for others they are addressable identities a
real Erlang process would carry.

There are two consumer profiles:

- **Mode-A standalone**: the Rust process is initiator-only. It
  opens a dist connection, fires RPC calls, reads typed
  replies, never accepts inbound dist connections. It has no
  real local process to be the "caller" -- it is the caller.
  Today this is the only shape erly-rpc supports. `Rpc::new`
  fabricates a `self_pid` once at construction time. The pid
  never receives mail; rex's reply path is send-not-monitor, so
  the lie is safe (`docs/by-design.md` covers the related
  `block_call` Gleader divergence). All client-crate identity
  is fabricated.

- **Mode-B / Mode-C node-hosted**: the Rust process is a full
  BEAM participant -- it has run `Node::start`, owns a
  `ProcessRegistry`, hosts real local pids with real
  `Mailbox`es, accepts inbound dist connections. The
  `erly-node-blocking` scope doc already covers this design end-to-end.
  When a Node is running, the fabricated-identity path becomes
  wasteful and dishonest:

  - The fabricated pid is never registered, so peers cannot
    address it back over later channels; replies to a real
    `gen_server:call` work today only because the matching
    happens via alias-mref correlation, not pid routing.
  - The fabricated `Gleader` cannot serve IO traffic --
    `io:format` output the remote function emits has no
    consumer; the messages route to a pid with no mailbox and
    are silently discarded.
  - `process_info(Pid, ...)` over RPC against a fabricated pid
    returns `undefined`; debugging tools that walk the peer's
    view of "who called me" see a phantom.

  With a real local pid drawn from the hosting Node's
  `ProcessRegistry`, all three of those become honest: replies
  route to a real mailbox the consumer can `recv` on, IO
  traffic to the Gleader pid arrives as messages the consumer
  can process, peer-side `process_info` sees a real live pid.

The two profiles are not "feature flag vs not" -- they are
distinct runtime shapes. Mode-A consumers do not pay for
ProcessRegistry; Mode-B/C consumers should not have to wrap
erly-rpc in glue every time they want their RPC traffic to
look honest from the peer's POV.

## Decision

Every client-style crate that synthesises caller identity
exposes **two constructors**:

1. **Standalone** (the existing shape): the constructor takes
   a typed identity struct the caller fabricated. The crate
   synthesises a pid against it and uses that pid for all
   outbound traffic.

   For `erly-rpc` this is `Rpc::new(local: LocalCaller,
   spawn_negotiated: bool) -> Rpc` (infallible; non-zero
   creation is enforced by `LocalCaller::creation: NonZeroU32`).

   This constructor stays the simplest path; it is the right
   shape for Mode-A initiator-only consumers, and it is the
   *only* shape for environments that have no `erly-node-blocking`
   running (a tool linked against the foundation crates without
   pulling layer 7).

2. **Node-bound**: the constructor takes a `&Node` (or a
   typed handle that derefs to one) plus the crate-specific
   options. It allocates or borrows a real local pid from the
   Node's `ProcessRegistry`, binds the client crate to that
   pid, and uses it for all outbound traffic. The returned
   tuple yields both the configured client state machine and
   the `Pid` the consumer should `recv` on to read replies.

   For `erly-rpc` this is
   `Rpc::with_node(node: &Node, spawn_negotiated: bool) ->
   (Rpc, Pid)` (infallible for the same reason as `Rpc::new`).

   The returned `Pid` is registered in the Node's process
   registry, has a real `Mailbox`, and receives all inbound
   messages directed at it -- whether they come from rex's
   reply path, from `gen_server:reply/2`, from a worker's
   `group_leader -> io ! _` traffic, or from any other peer
   process that addresses the pid directly.

The two constructors share the rest of the public surface
(verbs, `poll`, `cancel`, `on_event`, `on_disconnect`). The
only difference is whether the state machine owns a fabricated
identity or borrows a hosted one. State-machine logic does not
branch on which constructor was used.

### Identity flow conventions

- A Node-bound client crate stays alive for the lifetime of
  the pid it borrowed; when the consumer is done with the
  client (Drop / explicit `into_inner`), the client crate
  *unregisters the pid* from the Node's registry (if the pid
  was allocated by `with_node`) but *leaves the pid registered*
  (if the consumer passed in a pid they own via a future
  `with_node_pid(pid: Pid)` overload). The first case covers
  "make me a pid for this RPC client"; the second covers
  "I have a registered process; bind this RPC client to it."
  v0.1 ships the first; the second lands when a consumer asks.

- The Node-bound constructor never returns a `LocalCaller`
  struct to the consumer -- the underlying identity is a
  property of the Node, not a piece of data the consumer needs
  to know. Consumers that want to inspect "what pid am I
  presenting?" call `Rpc::self_pid()` as they would for the
  fabricated path.

- The `group_leader` slot on erpc traffic becomes meaningful
  with `with_node`. Default: the same pid the Node allocated
  for the rpc client (so IO routes back to the same mailbox).
  Override via `erpc_call_with_options(group_leader: Some(...))`
  to route IO to a different pid the consumer registered.

### Pattern generalises to phase-9.5 wrappers

Every phase-9.5 `-blocking` client wrapper that takes a
`Connection` (or wraps `erly-rpc::Rpc` internally) gains the
same two-constructor split:

- `XBlocking::connect(conn: Connection) -> XBlocking` (or
  current shape) -- standalone, fabricates identity through
  erly-rpc. (`with_node` moved to `Node::start_X` per ADR 0025.)
- `Node::start_X_blocking(&mut self, peer, ...) -> Result<...>`
  -- Node-bound, threads through to `Rpc::with_node` internally.

The wrappers do not need their own `LocalCaller` -- they
inherit it transitively from erly-rpc.

## Consequences

- **erly-rpc** ships both constructors at the next refactor
  pass. The Mode-A consumers' API is unchanged. The Mode-B/C
  path becomes available without forcing all consumers
  through it.

- **erly-node-blocking** exposes `ProcessRegistry::allocate_client_pid()`
  (or equivalent name) as the primitive that `with_node`
  constructors call. This is a `pub(crate)` or `pub` API
  depending on whether external crates need to plug in.

- **Scope-doc obligation**: every client-style crate that
  synthesises identity must declare both constructors in its
  scope doc's *Entry points* section, even if only the
  standalone one is implemented at v0.1. The Node-bound one is
  marked `// requires erly-node-blocking; lands when first Node-hosted
  consumer materialises` if not yet built. This keeps the
  pattern visible and prevents future crates from
  re-inventing the synthesis-only shape and then needing a
  breaking refactor when a Node-hosted consumer arrives.

- **Identity surprises stay documented in `by-design.md`**.
  The `block_call` Gleader divergence entry gets a follow-up
  note: "the fabricated-pid no-op is the standalone-only
  shape; with `Rpc::with_node` and a registered group-leader
  pid, IO routing is honest." Future identity divergences
  from OTP wire shape get the same treatment.

- **Mode-A consumers pay nothing.** Standalone constructors
  do not pull in `erly-node-blocking` (which sits at layer 7). The
  Node-bound constructor lives in a feature-gated module or
  in `erly-rpc-node` (a sibling adapter crate) if pulling
  `erly-node-blocking` transitively becomes a layer-rule issue --
  the layer check decides the shape at implementation time.

- **Trade-off accepted**: every consumer-facing API surface
  doubles. The cost is real (more docstrings, more tests,
  more review surface per crate). The benefit is that the
  two consumer profiles each get the honest shape, not the
  compromise that fits neither.

## Alternatives considered and rejected

- **Single constructor that takes `Option<&Node>`.** Cleaner
  on the type-signature axis, worse on the lifetime axis: a
  borrowed `&Node` would tie the client state machine to the
  Node's lifetime, contradicting the standalone case where
  there is no Node at all. The current shape lets standalone
  consumers ignore Node entirely.

- **Builder pattern.** `RpcBuilder::new().with_node(...).build()`
  reads nicely but hides the load-bearing distinction. Two
  named constructors make the choice explicit at construction
  site, which matches the loop.md "self-review of changes"
  discipline.

- **Mode-B/C as the only shape, with synthesis hidden inside
  a stub Node.** A "headless Node" mode that satisfies the
  Node-bound API without actually running a listener. Adds
  complexity to erly-node-blocking for the standalone case;
  rejected. The standalone case is the simpler one and
  should stay simple.

## References

- `docs/crates/erly-node-blocking.md` -- ProcessRegistry, NodeConfig,
  Mode B/C semantics.
- `docs/crates/erly-rpc.md` -- to gain the
  Node-bound constructor at next refactor pass.
- `docs/by-design.md` -- `block_call` Gleader divergence
  entry; resolved once Node-bound erly-rpc lands.
- ADR 0017 -- the sans-io / -live split. Node-bound
  constructors live on the -live side; the sans-io codec
  side stays identity-free.
- ADR 0012 -- `creation == 0` accept-as-local-encoding; the
  fabricated identity in the standalone constructor must
  carry a non-zero creation from the handshake.
