# erly-net-kernel-host-blocking

**Status:** anticipated (Wave 9 of the concurrency buildout)

**Layer:** 8 (depends on `erly-node-blocking` at layer 7; ADR 0031)

> **Substrate seam (ADR 0034) -- non-negotiable.** This host MUST be
> generic over the `NodeSubstrate` trait (`erly-node-substrate`), never
> bound to a concrete `erly-node-blocking` `Node`. The same host logic then serves
> `erly-node-blocking`, `erly-node-tokio`, and a bring-your-own
> cooperative scheduler (e.g. DREAM). The Node operations this host calls
> (spawn / send / monitor / link / exit / register / `reply_gen_call`
> and the driver-fed `MailboxEvent` stream) are exactly the coarse,
> non-blocking `NodeSubstrate` surface; bind to the trait, not the
> concrete type. Pre-1.0 there is no backcompat cost to doing this right
> now. See ADR 0034.

**Purpose:** Classifies [`NodeEvent::NetKernelQuery`] events from the consumer's
`Node::poll` drive loop into typed [`NetKernelEvent`] values. The node
(configured with `NetKernelStrategy::Participate`) handles the actual wire
replies; this crate gives consumers a typed view of each query for
observability, logging, or custom post-processing.

---

## Scope

### In scope

- `NetKernelHost::new() -> Self` -- stateless constructor.
- `NetKernelHost::handle_node_events(&[NodeEvent]) -> Vec<NetKernelEvent>`
  -- classifies all `NetKernelQuery` events in a batch; non-net_kernel events
  are silently skipped.
- `NetKernelEvent` enum with variants:
  - `Nodes { from: NodeName }` -- a `{nodes, ...}` gen_call from a peer.
  - `GetStatus { from: NodeName }` -- a `{get_status}` gen_call from a peer.
  - `MonitorNodes { from: NodeName, enabled: bool }` -- a `monitor_nodes`
    subscription request from a peer.
  - `Other { from: NodeName }` -- an unrecognised shape.
- `NetKernelHostError` (forward-compatible; no fallible operations at v0.1).

### Out of scope

- **Custom reply generation** (deferred): the host currently only observes
  queries; the node auto-replies via `NetKernelStrategy::Participate`. A
  future extension would register the host as a `net_kernel` responder so
  consumers can generate custom replies (e.g. a filtered node list). Trigger:
  a consumer needs more than the default `Participate` reply.
- **`net_kernel:nodename/0` response** (deferred): `nodename` is handled inside
  the node's handshake machinery, not via the post-handshake gen_call path
  covered here. A `nodename` query arriving as a gen_call would surface as
  `NetKernelEvent::Other`; no erly node currently generates such a query.
- **`allowed/0` response** (deferred; out-of-domain at v0.1): OTP's `allowed/0`
  queries a local allowed-nodes list managed by `net_kernel` internals. A
  Rust-side allowed-nodes policy belongs in the node config, not in a host
  crate. Trigger: a consumer needs to control which peer nodes are allowed to
  connect.
- **`get_net_ticktime/0` response** (deferred): the tick time is a node-config
  value; the host would need to read `NodeConfig::net_ticktime` and encode the
  reply. Not yet needed.
- **Thread ownership** (out-of-domain): the host is stateless; it does not own
  or spawn threads.

---

## Design notes

`NetKernelHost` is stateless because the node already handles all reply
generation when configured with `NetKernelStrategy::Participate`. The
host-crate value-add is typed event surfacing, not reply control.

The `net_kernel` name is dispatched inside the node before the registered-name
table is consulted (`node.rs:1988`). A host crate cannot intercept by
registering as `net_kernel`; the observer pattern via `NodeEvent` is the only
viable design at this layer.

---

## OTP compatibility

The `net_kernel` gen_server protocol is stable across OTP 24-29. The query
shapes classified here are unchanged across that range.

---

## Benchmarks

Cold-path, "don't be embarrassing": `handle_node_events` is a linear scan
over a `Vec<NodeEvent>` with a match arm per element. No allocation on the
hot path for empty input. Deferred per ADR 0015; trigger: a consumer
with a measured event-rate concern.

---

## Open questions

None.
