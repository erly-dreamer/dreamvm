# 0031: Host crates for local protocol participation

Status: Proposed
Date: 2026-05-24

## Context

`rizer-node-blocking` (formerly `rizer-node`, renamed per
ADR 0032; v0.1) implements the visible-real-node topology: a Rust process that binds a listener, registers with
EPMD, accepts inbound dist connections, owns local pids and
mailboxes, registers names, and participates in link/monitor
semantics. It is the substrate for cluster-member orchestration
controllers, Rust-side OTP-equivalent applications, and any
other long-running consumer that needs to BE a BEAM node.

ADR 0028 introduces `rizer-node-tokio` as an async sibling.
With both nodes in place, a remaining question is: how do
local participants in cluster-wide protocols (`pg`, `global`,
`supervisor`, code-server, erpc server, io_server) get built?

These are server-side counterparts to the existing client-side
capability crates. `rizer-supervisor` (codec) and
`rizer-supervisor-blocking` (client) cover "query a remote
supervisor"; the gap is "BE a supervisor that remote consumers
can query." Similarly for `pg`, `global`, etc.

These hosting concerns share a common shape:

- They compose on top of a Node (one of `rizer-node-blocking`,
  `rizer-node-tokio`).
- They register handlers for incoming peer messages targeting
  specific name, pid, or alias destinations.
- They reply to peer queries via the Node's `reply_gen_call` or
  the `NodeReplyHandle` (Send + Sync) for cross-thread work.
- They hold mutable state (group memberships, registries,
  supervision trees) that is local to the Node.

A separate crate per hosting concern is the right granularity
(focused, clear consumer profile, ADR-0005-shaped), but the
family needs a clear naming convention to keep client and host
crates distinguishable.

## Decision

### Naming: `rizer-<capability>-host` everywhere, no exceptions

A host crate is named `rizer-<capability>-host`. The hyphen-
suffix distinguishes it from:

- `rizer-<capability>` -- the sans-io codec (used by both
  client and host for wire shape).
- `rizer-<capability>-blocking` -- the blocking client (we call
  out to a remote `<capability>` server).
- `rizer-<capability>-tokio` -- the tokio client (same, async).
- `rizer-<capability>-host-{blocking,tokio}` -- the local
  participation (peers call us for `<capability>` services).

Examples:

- `rizer-pg-host-{blocking,tokio}` -- local pg scope participant.
- `rizer-global-host-{blocking,tokio}` -- local global registry.
- `rizer-supervisor-host-{blocking,tokio}` -- local supervisor tree.
- `rizer-code-host-{blocking,tokio}` -- respond to peer code: queries.
- `rizer-erpc-host-{blocking,tokio}` -- handle incoming erpc spawn requests.
- `rizer-io-host-{blocking,tokio}` -- handle io_protocol on our group leader.
- `rizer-net-kernel-host-{blocking,tokio}` -- respond to peer net_kernel queries.
- `rizer-genserver-{blocking,tokio}` -- gen_server callback model
  (not really a "host crate" in the cluster-participation sense;
  classified here because it composes the same way and lives at
  the same layer).

A `-server` carve-out for capabilities whose OTP-side name
uses "_server" (`code_server`, `io_server`, `erpc_server`)
would match OTP vocabulary at the cost of workspace
consistency. The convention chooses consistency: one rule,
one suffix family. See ADR 0032 for the trade-off.

### Runtime: each host crate exists once, in two flavours

A host crate inherits the runtime of the Node it composes
with. Practically, host crates ship as two variants:

```
rizer-<capability>-host-blocking   composes with rizer-node-blocking
rizer-<capability>-host-tokio      composes with rizer-node-tokio
```

This mirrors the client triplet (ADR 0029). Three blocking-side
crates plus three tokio-side crates per fully-built capability:

```
rizer-pg            sans-io codec
rizer-pg-blocking   client (we call out, blocking)
rizer-pg-tokio      client (we call out, async)
rizer-pg-host-blocking   host (peers call us, our Node is blocking)
rizer-pg-host-tokio       host (peers call us, our Node is async)
```

For capabilities where the host has substantial complexity
(`global`, `supervisor`), the host crate may carry sans-io
helpers that both runtimes use. The blocking and tokio host
crates share a `rizer-<capability>-host-core` if the seam is
load-bearing. This is the "split when the seam is load-bearing"
principle from ADR 0017's intent.

### Layer position

Host crates live at **layer 8 minimum** in `cargo xtask
check-layers`. `rizer-node-{blocking,tokio}` is at layer 7
(`rizer-node-blocking` and `rizer-node-tokio` both at layer 7);
host crates depend on Node,
so they sit above. Some hosts may need to query *other peers*
in the cluster (e.g. `rizer-pg-host` doing scope sync against
other pg participants), which means they also depend on the
matching capability client at layer 5. Same-layer DAGs apply
within layer 8 if hosts depend on each other.

The layer map (`crates/xtask/src/main.rs::layer_map`) gains
a layer 8 entry. Today layer 7 is the top occupied; layer 8
becomes the new top until application crates surface above it.

### Initial set (in priority order)

**Tier 1 -- natural extensions of `rizer-node-{blocking,tokio}`**:

- `rizer-genserver-blocking` + `rizer-genserver-tokio` -- gen_server
  callback model. Trait with `init`, `handle_call`,
  `handle_cast`, `handle_info`, `terminate`. Routes incoming
  gen_call envelopes to `handle_call`, regular messages to
  `handle_info`, uses `reply_gen_call` for replies.
- `rizer-supervisor-host-{blocking,tokio}` -- local supervisor
  tree built atop Node's mailbox + spawn + link/monitor
  machinery. Restart strategies: `one_for_one`, `one_for_all`,
  `rest_for_one`, `simple_one_for_one`. Children are
  references to local pids; supervisor uses links/monitors to
  detect failures.

**Tier 2 -- local participation in cluster-wide protocols**:

- `rizer-pg-host-{blocking,tokio}` -- local pg scope
  participant. Multi-node lock-set protocol documented in OTP
  `kernel/src/pg.erl`. Non-trivial.
- `rizer-erpc-host-{blocking,tokio}` -- ergonomic wrapper
  over `Node::SpawnDecision::Defer` with a worker pool.
  Blocking variant uses a thread pool; tokio variant spawns a
  task per request.
- `rizer-code-host-{blocking,tokio}` -- respond to peer
  `code:which_module_is_loaded`, `code:load_module`, etc. Maps
  incoming queries onto a consumer-supplied module table.

**Tier 3 -- less common, longer tail**:

- `rizer-global-host-{blocking,tokio}` -- local global name
  registry participant with quorum locking. Heavier than pg
  (`new_nodes`, `lock_set`, `async_del_name`, ...). Many
  consumers will skip this and use pg.
- `rizer-io-host-{blocking,tokio}` -- handle io_protocol
  messages targeting our group leader. Useful for "redirect
  peer-side IO to our logs" workflows.
- `rizer-net-kernel-host-{blocking,tokio}` -- respond to peer
  `net_kernel:nodename`, `get_state`, etc.

### Required Node API extensions

The host crates need primitives the Node crates do not fully
expose today. The blocking-side extensions land in
`rizer-node-blocking` *before* the host tier 1 crates start;
`rizer-node-tokio` inherits them by design at rewrite time
(see ADR 0028 sequencing).

Specifically:

- **Pluggable gen_call dispatch.** Today gen_call routing in
  the Node crate is hardcoded against a fixed module list
  (`process_info`, `registered_name`, ...) in `node.rs`. Host
  crates registering a local pid that should receive
  gen_calls need a registration path. Two viable shapes:
  - Generic handler trait:
    `register_gen_call_handler(pid, Arc<dyn GenCallHandler>)`.
  - Enriched mailbox: `subscribe(pid) -> Mailbox` already
    exists; `MailboxEvent` grows a `GenCall { envelope,
    reply_handle }` variant that the consumer handles.
  
  The mailbox-enriched shape composes more naturally with
  `rizer-genserver`'s `handle_call` callback dispatch
  (consumer-drives, same as today's mailbox-recv pattern).
  Probably the right choice; the API extension is small.

- **System-message handling registration.** OTP gen_server-
  shaped processes respond to `sys:get_status`, `sys:get_state`,
  `sys:trace`, etc. via a `sys` system-message protocol. The
  Node needs to route these to the gen_server-host's handler
  alongside gen_calls. Same mailbox-enriched approach works.

- **Process flags exposed on Mailbox.** `trap_exit` is already
  on `Mailbox`. `format_status_callback`, `priority`, etc.
  surface as host-crate adds.

These additions are sketched here; the actual `rizer-node-blocking`
scope-doc edits that introduce them are separate work that
must land before the host tier 1 crates start.

### Sketch: gen_call envelope flow through `rizer-genserver-tokio`

To make the host-crate composition concrete, here is the flow
for a peer-side `gen_server:call({my_service, our_node}, Msg)`
arriving at a `rizer-genserver-tokio` callback:

```
1. Peer-side BEAM does `gen_server:call/2`, sending a
   `{'$gen_call', {From, MRef}, Msg}` to our local
   `my_service` registered pid.

2. `rizer-node-tokio`'s drive loop receives a DistEvent
   targeting our pid. It parses the gen_call envelope shape
   (see rizer_node::GenCallEnvelope) and routes to the
   handler registered for that pid.

3. The handler, registered by `rizer-genserver-tokio` at
   spawn time, receives the envelope. It calls the
   user's `handle_call(state, msg)` async fn.

4. The user's async fn returns CallReply::Reply(reply, state)
   or CallReply::Defer(handle, state).

5. On Reply, the genserver host immediately sends the reply
   to the peer via Node::reply_gen_call(envelope, reply).

6. On Defer, the host stashes the NodeReplyHandle and
   spawns a follow-up task that eventually calls
   reply_gen_call from any tokio task.

7. Peer-side BEAM's gen_server:call returns once the reply
   arrives.
```

The reply path is intentionally symmetric with `Node::
SpawnDecision::Defer` from `rizer-node-blocking`'s erpc spawn handling:
both surfaces let a host crate hand work off to a worker pool
(or another task) and reply asynchronously without holding the
Node's drive loop. The `NodeReplyHandle` is `Send + Sync`
which is what makes that possible.

The blocking variant `rizer-genserver-blocking` uses the same
shape, with the user-supplied `handle_call` being a normal
`fn` driven on a consumer-owned worker thread.

### Composition: hybrid with ADR 0025

ADR 0025 mandates that Node-bound capability clients are
constructed via `Node::start_X` methods. The host-crate family
adopts an **asymmetric pattern**:

- **Capability clients (`rizer-X-{blocking,tokio}`)**: per
  ADR 0025, the Node-bound constructor lives on `Node`:
  `node.start_supervisor()`, `node.start_pg()`, etc. This
  preserves the layer rule (client at layer 5 cannot depend
  on Node at layer 7; the constructor on Node bridges).

- **Host crates (`rizer-X-host-{blocking,tokio}`)**: at layer 8,
  ABOVE Node. They can depend on Node directly, so the
  constructor lives on the host crate:
  `SupervisorHost::with_node(&node, ...)`. The host registers
  itself into the Node's state; the natural ownership flow
  is host-creates-itself-from-Node-reference, not
  Node-spawns-host.

This asymmetry is intentional and worth calling out: clients
and hosts compose with Node via different patterns because
they fill different roles. ADR 0025's "Node owns start
methods" rule applies to the original case (Node-bound
clients) and is preserved. Host crates use the layer-natural
`with_node(&Node, ...)` pattern.

The fan-out cost of ADR 0025 doubles with the runtime split:
both `rizer-node-blocking` and `rizer-node-tokio` host their
own `Node::start_X` methods for every supported client. This
is structural and unavoidable while preserving ADR 0025's
layer-rule reasoning.

### Composition example

A consumer building a cluster-member controller composes:

```rust
use rizer_node_tokio::{Node, NodeConfig};
use rizer_supervisor_host_tokio::{SupervisorHost, RestartStrategy};
use rizer_pg_host_tokio::PgHost;
use rizer_code_host_tokio::CodeHost;

let node = Node::start(config).await?;

// Hosts: layer-8, compose-from-node pattern.
let supervisor = SupervisorHost::with_node(&node, RestartStrategy::OneForOne);
let pg = PgHost::with_node(&node, "my_app".into()).await?;
let code = CodeHost::with_node(&node, my_modules);

// Local processes spawn under the supervisor.
let service_pid = supervisor.start_child(MyService::default()).await?;
node.register_name("my_service".into(), service_pid).await?;

// ... node now serves peers via supervisor + pg + code semantics ...

node.run_until_shutdown().await
```

Each host crate is independently optional. A consumer who only
needs supervision but not pg pulls in only `-supervisor-host`.

### What's NOT in host crates

- **OTP-side BIF implementation faithfulness as a goal**: hosts
  implement the wire protocols, not BEAM-internal semantics.
  Where OTP and our implementation differ in non-observable
  ways (internal data structures, exact reduction counts),
  we accept the difference. Where they differ observably (wire
  shape, signal ordering, link/monitor propagation), we match
  OTP per the ecosystem-citizenship discipline.
- **Cluster-wide locking primitives outside of pg/global**: not
  scoped. Consumers needing distributed locking implement it
  in their application layer.
- **Hot code reload at the host level**: HCR safety analysis is
  client-side analysis; hosting hot code reload requests
  (`code:load_module` shipping new beam files) is out of scope
  for the initial host crates.

## Consequences

- Up to ~12-16 new crates as the host family fills out, spread
  across tiers. Each is small and focused.
- The roadmap (`docs/design/02-roadmap.md`) gains the host-crate
  tier with explicit tier-1 / tier-2 / tier-3 sequencing.
- `rizer-node-{blocking,tokio}` is the substrate. Its public
  surface needs to be hospitable to host crates (handler
  registration, callback routing, name-to-pid lookup); the
  existing surface already supports much of this, but the
  buildout will surface refinements.
- The naming convention (`-host`, `-server` for OTP-faithful
  alternatives) is documented in ADR 0032.
- The supervision / gen_server / mailbox tier means rizer
  edges toward being a full actor framework on the Rust side
  for consumers who want one. This is consistent with the
  toolbox framing: we are not building an actor framework as
  a product, but we are providing the building blocks for a
  consumer to build one (and more).

## Alternatives considered

- **Roll host machinery into the Node crate**: rejected. `rizer-
  node` is the substrate; hosts are layered on top. Combining
  them violates ADR 0005 (per-crate scope) and creates a
  monolith.
- **One mega `rizer-host` crate covering all protocols**:
  rejected. Each capability has its own complexity profile;
  bundling them forces consumers who want only supervision to
  pull in pg, global, code-server, etc. Goes against the
  focused-crate principle.
- **Hosts as feature flags inside the capability codec crate**:
  rejected. Feature flags are additive; mutually-exclusive
  client/host gating breaks (see ADR 0029).

## References

- ADR 0005 (per-crate scope docs) -- every host crate gets one.
- ADR 0017 (sans-io / live split, broadened by ADR 0029) -- the
  precedent for splitting client and host concerns.
- ADR 0028 (async runtime strategy) -- establishes the
  blocking + tokio pair for the Node and its hosts.
- ADR 0029 (capability triplet) -- clients; hosts are a
  separate axis.
- ADR 0032 (naming convention) -- the `-host` / `-server`
  suffix.
- `docs/crates/rizer-node-blocking.md` (and future
  `rizer-node-tokio.md`) -- the substrate scope docs.
- `docs/design/06-concurrency-direction.md` -- master strategy.
