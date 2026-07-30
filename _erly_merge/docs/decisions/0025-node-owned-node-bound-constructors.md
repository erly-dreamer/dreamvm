# 0025: Node-owned constructors for Node-bound client-state machines

Status: Accepted (amends ADR 0024's `with_node(&Node)` placement; the
Node-bound entry point lives on `erly-node-blocking::Node` as `start_X`)
Date: 2026-05-19

## Context

ADR 0022 introduced the **standalone** vs **Node-bound**
constructor pattern for client-style crates (`erly-rpc` and the
phase-9.5 `-blocking` clients). ADR 0024 made the Node-bound
constructor the canonical multi-family adapter-sharing entry
point and named its anticipated signature uniformly as
`XBlocking::with_node(&Node, ...)`.

The signature as written cannot live in the client crate. The
crates that own the standalone constructors are layer 4
(`erly-rpc`) or layer 5 (the `-blocking` clients); `erly-node-blocking` is
layer 7. `cargo xtask check-layers` forbids upward deps, and
Cargo would refuse the cycle besides (`erly-node-blocking` already
depends on `erly-rpc` and -- once the Node-bound surface lands
on each family -- will depend on every `-blocking` client crate too).

ADR 0024's *Implementation sequencing* section explicitly
deferred the resolution:

> The layer rule decides at implementation time whether
> `with_node` lives in a module gated by a `node` feature, in a
> sibling `erly-X-live-node` crate, or behind a transitive dep
> that the layer-checker permits.

Wave 4 has shipped `erly-node-blocking` at `ready (v0.1)`. The first
Node-hosted consumer surface (a multi-family RPC wishlist entry
from a downstream operator tool) is the forcing
function ADR 0022 named. The deferred question is now in the
critical path: every `-blocking` client crate's scope-doc declaration of
`XBlocking::with_node(&Node, ...)` is aspirational until this is
resolved, and the next phase of buildouts cannot ship that
constructor under any signature.

The three options ADR 0024 enumerated:

1. **Feature-gated dep.** `erly-rpc` (and each `-blocking` crate)
   declares an optional `node` feature that pulls in
   `erly-node-blocking`, gating the `with_node` constructor behind it.

2. **Sibling `erly-X-blocking-node` adapter crate per family.** A
   new layer-7 crate per client family, each exposing a thin
   constructor that builds the underlying blocking client from a Node
   handle plus the family's existing `with_adapter` entry point.

3. **Move the entry point onto `Node`.** `Node::start_rpc(...)`
   and a `Node::start_X_blocking(...)` method per live family,
   living in `erly-node-blocking` and importing the relevant client
   crate as a normal downward dep.

## Decision

**Option 3.** The Node-bound entry point for every client-style
crate lives on `erly-node-blocking` as a `Node::start_X` method.

The canonical signature for `erly-rpc`:

```rust
impl Node {
    pub fn start_rpc(
        &self,
        spawn_negotiated: bool,
    ) -> (Rpc, Pid);
}
```

The canonical signature for each `-blocking` family
(`erly-process-info-blocking`, `erly-system-info-blocking`, etc.):

```rust
impl Node {
    pub fn start_process_info_blocking(&self) -> (ProcessInfoClient, Pid);
    pub fn start_system_info_blocking(&self) -> (SystemInfoClient, Pid);
    // ... one per family per the ADR 0024 scope list ...
}
```

Each method allocates a fresh local pid from the Node's
`ProcessRegistry` (the `allocate_client_pid` primitive named in
`docs/crates/erly-node-blocking.md`), wires the client state machine to
the Node-owned adapter borrow (whose exact shape -- `&mut
Adapter`, `Rc<RefCell<...>>`, typed handle -- is settled in the
`erly-node-blocking` buildout per ADR 0024 and is internal to
`erly-node-blocking`), and returns the configured client plus the
allocated pid so the consumer can `recv` on the mailbox.

The existing `XLive::new` / `Rpc::new` (standalone) and
`XLive::with_adapter` / `Rpc::with_adapter` (caller-built
adapter, including TLS) constructors stay on the client crate.
The three entry points each live where their dependencies fit:

| Constructor                      | Crate          | Layer | Purpose                          |
|----------------------------------|----------------|-------|----------------------------------|
| `Rpc::new` / `XLive::new`        | client crate   | 4 / 5 | Mode-A standalone, no Node       |
| `Rpc::with_adapter`              | client crate   | 4 / 5 | Caller-built adapter (TLS, test) |
| `XLive::with_adapter`            | client crate   | 5     | Caller-built adapter (TLS, test) |
| `Node::start_rpc`                | `erly-node-blocking`   | 7     | Node-bound, shared adapter       |
| `Node::start_X_blocking`             | `erly-node-blocking`   | 7     | Node-bound, shared adapter       |

The reader of `erly-rpc`'s scope doc sees two constructors on
`Rpc` (`new`, `with_adapter`) and an *Entry points* cross-
reference noting that the Node-bound constructor lives in
`erly-node-blocking` as `Node::start_rpc`. The reader of `erly-node-blocking`'s
scope doc sees the full Node-bound construction surface
(`start_rpc` plus one method per `-live` family) in one place.

### Scope

This ADR governs every client-style crate ADR 0022 and ADR 0024
cover:

- `erly-rpc` -- `Node::start_rpc`.
- All 15 `-live` wrappers ADR 0024 enumerated -- one
  `Node::start_X_blocking` method per crate.
- New `-blocking` crates landing in subsequent waves
  (`erly-port-info-blocking`, `erly-code-blocking`,
  `erly-file-blocking`, `erly-cover-blocking`) -- same pattern from
  day one, declared in their scope docs.

`erly-cluster::Session` is borrow-based today
(`Session::new(&mut Rpc, &mut Adapter)`) and is not a client-
style crate; this ADR does not change its constructor shape.
ADR 0024's note that a Node-aware `Session` ergonomics layer may
earn its place later still stands; if it does, it follows the
same `Node::start_session` pattern.

## Consequences

- **One crate change for the full sweep.** Adding the
  `start_X` surface lands as a sequence of `erly-node-blocking`
  patches (one per family, each adding a downward dep on the
  relevant client crate and a thin shim that calls the
  family's `with_adapter`). No new crates, no per-family
  feature flags, no cycle.

- **`erly-node-blocking` grows ~16 constructor methods.** Each is a
  short shim: allocate a pid, borrow the adapter, hand both to
  the family's `with_adapter`. The methods share a common shape
  (`-> (XLive, Pid)`); the file that hosts them is a manifest
  of "what client families this Node can host." This is the
  intended cohesion: the Node *is* the host, and the surface of
  hostable client families belongs to it.

- **Scope-doc framing shifts.** Every client crate's *Entry
  points* section names two constructors on the type itself
  (`new`, `with_adapter`) and cross-references the Node-bound
  constructor as `erly_node::Node::start_X`. The
  `XLive::with_node(&Node, ...)` declarations currently in 15
  `-live` scope docs and in `docs/crates/erly-rpc.md` are
  reworked to point at `Node::start_X` instead. The wider
  `with_node` naming convention ADR 0024 introduced as a verb
  on the client type retires in favour of `Node::start_X` as a
  method on the host.

- **Reader experience: discoverability.** The reader of
  `erly-rpc::Rpc` does not see the Node-bound constructor on
  the type; they see it called out in the scope doc and the
  type-level rustdoc comment. The trade-off is real but small:
  the alternative (option 2, sibling crates) would also force
  the reader to discover the constructor in a sibling crate,
  and option 1 (feature gate) was non-starter. The cross-
  reference is the right cost to pay for keeping the layer
  rule strict.

- **`Adapter` borrow primitive lives in `erly-node-blocking`.** Since
  every Node-bound constructor is now a Node method, the
  adapter-borrow shape (whether `Node` exposes `&mut Adapter`,
  an `Rc<RefCell<...>>`, or a typed handle) is fully internal
  to `erly-node-blocking`. Each `start_X` method picks the shape that
  fits its call. The decision ADR 0024 deferred to "the
  erly-node-blocking buildout" lands inside the same crate that hosts
  the methods.

- **No backcompat impact.** The `with_node` constructors named
  in scope docs across the project have not shipped on any
  crate. The scope-doc rewrite is documentation only; the
  erly-node-blocking implementation surface lands when the first
  consumer (a downstream operator tool) asks for it.

- **Shapeless-crate non-goal honoured.** The CLAUDE.md non-
  goal of "shapeless new crates" (no articulable responsibility,
  no consumer profile) is the deciding factor against option 2.
  Sixteen `erly-X-live-node` thin-shim crates would be exactly
  the kind of crate the non-goal names.

- **Test discipline unaffected.** Unit tests for `start_X`
  live in `erly-node-blocking`'s test suite, exercising a real Node
  end-to-end against `MockAdapter`. The client crate's own
  unit tests continue to cover the standalone and
  `with_adapter` paths without depending on `erly-node-blocking`.

## Alternatives considered and rejected

- **Feature-gated dep (option 1).** Dead on arrival. A `node`
  feature on `erly-rpc` that pulls in `erly-node-blocking` is a Cargo
  cycle: `erly-node-blocking` already depends on `erly-rpc`. Even if
  the cycle were resolvable (e.g. by carving out
  `erly-node-trait` for the borrowed primitives),
  `xtask check-layers` rejects the upward dep regardless of
  feature gating -- the layer rule is dep-graph-based, not
  cfg-conditional. ADR 0024's enumeration kept this option for
  completeness; closing the deferred question requires naming
  it dead.

- **Sibling `erly-X-live-node` adapter crate per family
  (option 2).** Works on the layer-rule axis. Fails on the
  shapeless-crate non-goal: each new crate would be a single-
  file constructor shim with no independent responsibility, no
  oracle, no consumer profile distinct from the underlying
  `-live` crate. Sixteen of those crates would multiply the
  Cargo.toml / scope-doc / gate-walking overhead across the
  workspace for no concept the reader recognises. The
  "shapeless new crates" non-goal names this exact pattern.

- **Trait-based inversion** (a `NodeHost` trait in `erly-rpc`
  implemented by `erly-node-blocking`). The client crate would own the
  trait and the constructor signature
  (`Rpc::with_node<N: NodeHost>(&N, ...)`). Single-implementer
  abstraction in a project whose simplicity stewardship calls
  out "single-user abstraction = costume." The trait would
  need to expose enough Node-internal surface (pid allocation,
  adapter borrow, peer-info access) to wire any client family,
  which collapses to leaking the Node's internals through a
  named seam that exists only to placate the layer-checker.
  Rejected.

- **Hoist `Rpc` to layer 7.** Would let `Rpc` import `Node`
  directly. Rejected because the standalone shape of `erly-rpc`
  is genuinely sans-io / sans-runtime and belongs at the
  layer-4 protocol tier. Moving the whole crate up to layer 7
  to accommodate one Node-bound constructor inverts the
  dependency story.

- **Keep `with_node` on the client crate and add a runtime
  panic at construction if the layer check is bypassed.** A
  joke option; included only to note that loosening the layer
  rule is not on the table. ADR 0001 / ADR 0009 are the
  contract.

## Migration

No code changes ship with this ADR. The scope-doc sweep
accompanies it:

- `docs/crates/erly-rpc.md` -- replace the
  `Rpc::with_node(&Node, ...)` declaration with a cross-
  reference to `Node::start_rpc`. The *Node-bound* paragraph
  stays; only the constructor name and host crate change.
- `docs/crates/erly-node-blocking.md` -- add the `start_rpc` plus
  `start_X_live` family to the *Hosting client-state machines*
  section as the canonical Node-bound construction surface.
- The 15 existing `-live` crate scope docs -- each replaces
  its `XLive::with_node(&Node, ...)` declaration with the
  `Node::start_X_blocking` cross-reference. The *Node-bound*
  framing in the *Consumer profiles* section stays; only the
  constructor location changes.

The downstream operator toolkit's multi-family RPC wishlist entry is
rewritten as part of the same pass, since the closing of that
wish depends on the `Node::start_X` surface, not on a per-crate
`with_node` constructor.

## References

- **ADR 0017** -- phase-9.5 sans-io / -live split; introduced
  the per-family `-live` crates this ADR governs.
- **ADR 0022** -- introduced standalone vs Node-bound
  constructors for client-style crates. This ADR resolves the
  layer-rule placement of the Node-bound half.
- **ADR 0024** -- named `with_node` as the canonical multi-
  family adapter-sharing entry point and deferred the layer-
  rule resolution to "the erly-node-blocking buildout." This ADR
  closes that deferred question.
- **ADR 0001 / ADR 0009** -- the layer rule (same-layer DAGs
  allowed, upward deps rejected) the resolution is bound by.
- **CLAUDE.md "Non-goals"** -- the "shapeless new crates"
  entry that rules out option 2.
- **`docs/crates/erly-node-blocking.md`** -- the host crate that gains
  the `start_X` surface.
- **`docs/stewardship/capability-family-shape.md`** -- the shared
  shape every `-live` crate follows; gains the Node-bound
  cross-reference clarification in the scope-doc sweep.

## Amendment (2026-05-21): adapter-borrow shape, real signatures, the `Rpc::self_pid` prerequisite

The original Decision framed each `start_X` as "a short shim:
allocate a pid, borrow the Node-owned adapter, hand both to the
family's `with_adapter`," and deferred the adapter-borrow shape to
"the erly-node-blocking buildout." Grounding the design against the code
(`node.rs`, `erly-rpc/src/state.rs`, the `-live` `client.rs`
files, `erly-rpc-blocking/src/drive.rs`) surfaced facts the
"short shim, no code prerequisites" framing missed. The Option-3
decision (the entry point lives on `Node`) is unchanged; the shim
is real but it sits on top of three things the original text did
not name.

### 1. The adapter borrow is a typed `NodePeerHandle`, not a bare borrow

A single dist connection's event stream has exactly one reader.
A Node-hosted client cannot read the peer socket directly: the
blocking drive loop (`erly-rpc-blocking::drive`) feeds *every*
polled event to its `Rpc`, which silently drops events it does
not recognise. A Node-hosted client reading the socket would
therefore consume the Node's own inbound traffic (link/monitor
signals, sends to the Node's registered pids) and drop it -- the
Node would lose its own messages during every RPC.

The adapter handed to `with_adapter` is a typed `NodePeerHandle`
(internal to `erly-node-blocking`) implementing `erly_erldist::Adapter`:

- `send` writes on the target peer's `PeerEntry.connection`.
- `poll` reads that peer's socket once, then **split-routes**.
  Only the RPC-reply carriers go to the client's drive loop:
  `AliasSend` (the modern `gen_server:call` / `rpc:call` reply
  shape -- the one variant returned without a target check, since
  the alias `Ref` does not name a pid and the index is private to
  the `Rpc`; safe per the invariant below) and `SpawnReply` /
  `MonitorPExit` / `PayloadMonitorPExit` filtered by
  `to == self_pid` (erpc / spawn replies). **Everything else** is
  dispatched into the Node via the existing `Node::route_dist_event`
  path. Crucially that includes `Send` / `SendSender` *to*
  `self_pid` (peer-side IO -- the called function's `io:format` via
  `group_leader = self_pid` -- and other sends, which ADR 0024
  promised land in the client's mailbox) and `MonitorP` *to*
  `self_pid` (a real monitor on a now-real pid, which the Node
  handles correctly -- the standalone `Rpc`'s `noproc` auto-reply is
  a fabricated-pid fiction that is wrong under a Node-allocated
  pid). A disconnect (`Closed` / `BadFrame` / a peer-poll error)
  is returned to the client (so its `Rpc` sees `NodeDown`) *and*
  triggers the Node's peer cleanup (mailbox routing, link/monitor
  bookkeeping, handler dispatch).

A consequence of routing `Send`-to-`self_pid` to the Node: a
Node-hosted client's RPC replies must be **alias-based** (the
`rpc:call` / `gen_server:call` / `erpc` paths -- which is what all
the `-live` families and `Rpc::call` use; their replies are
`AliasSend` / `SpawnReply` / `MonitorPExit`). The legacy
`rpc:server_call`, whose reply is a bare `Send` to `self_pid`,
would be routed to the mailbox rather than claimed by the `Rpc`, so
it is not supported Node-hosted -- use an alias-based call instead.
This is a deliberate, documented boundary (and reversible: the
correct-under-all-paths form is the offer-to-rpc-first driver noted
below).

`route_dist_event` is already a per-event entry point decoupled
from the read loop (`Node::poll` reads a batch, then calls it
once per event), so split-routing reuses it without rewriting the
router. The buildout groups the routed-over Node state into an
internal `NodeCore` (the registries, mailbox manager, peer
registry, handlers) so both `Node::poll` and `NodePeerHandle::poll`
can drive it; `Node` retains the lifecycle-only bits (`listener`,
EPMD, accept/tick) and an `Rc<RefCell<NodeCore>>`. This is a
field-grouping move, not a logic change.

**Why the over-approximation is sound (not a limitation).** The
handle cannot read the client `Rpc`'s private alias index, so it
returns *all* `AliasSend` events to the client and routes the rest.
The concern would be a stray `AliasSend` -- a reply to some *other*
outstanding alias request -- being handed to this client's `Rpc`,
which would drop it. Under the single-threaded blocking model that
stray cannot exist: an `AliasSend` is a reply to an outstanding
alias-tagged request, and every operation (the client RPC *and* any
Node-initiated RPC) drives to completion before the next begins, so
at most one alias request is outstanding at any instant -- the one
this client is driving. The only `AliasSend` reachable on the
socket during the drive is therefore this client's own reply.
Unsolicited peer traffic is never `AliasSend` (it is `RegSend` /
`Send` to a named or pid target, which the split routes to the
Node), and the Node answers *incoming* requests inline inside
`route_dist_event` (the `dispatch_*` helpers call
`connection.send`), so the Node stays responsive during a long
client RPC and its consumer-facing events buffer in
`pending_events` rather than being lost.

The invariant this rests on -- at most one alias request
outstanding at a time -- is intrinsic to the sans-io blocking tier
(ADR 0002). It is violated only by genuine concurrency (multiple
clients driving one Node at once) or non-blocking / pipelined
Node-initiated requests, neither of which is reachable without a
concurrent-Node redesign (thread-safe registries + per-peer
drivers) that is a separate effort with its own forcing function.
**If that redesign ever lands, revisit the split:** the
correct-under-concurrency form is a erly-node-side drive loop
(replacing the generic `erly-rpc-blocking::drive`) that owns both
the `Rpc` and the routing target and keys the split on
`Rpc::on_event`'s return value. We deliberately do *not* build that
now -- it would mean restructuring the ~18 owned-adapter `-live`
clients to be generic over a driver trait, buying correctness only
for a concurrency model the tier does not support: the
over-engineering the simplicity stewardship warns against. A
buildout test still exercises Node-traffic interleaving during a
client RPC to lock the routing behaviour in.

### 2. Interior mutability: `Rc<RefCell<NodeCore>>`, single-threaded

`with_adapter(adapter: A, ...)` takes the adapter by value and the
client owns it for its lifetime, so the handle cannot hold
`&mut Node` (that would exclusively borrow the Node for the whole
client lifetime, blocking `Node::poll` and any second client).
The stack is single-threaded by design (`Node::poll(&mut self)`;
ADR 0002 bans async in this tier; the documented `NodeEngine`
consumer is single-threaded per instance). The handle therefore
holds `Rc<RefCell<NodeCore>>`; Node-hosted clients are `!Send`,
matching BEAM's "message the scheduler, do not lock the node"
model. Cross-thread use is the actor pattern (a channel to the
Node's thread), not shared locking.

`Arc<Mutex<Node>>` (serialises everything for false concurrency)
and per-peer `Arc<Mutex>` + a shared mailbox manager (a
speculative redesign of a `ready` crate with no consumer demand)
are both rejected. No re-entrant `RefCell` panic: `route_dist_event`
and the disconnect-cleanup helpers touch only `NodeCore` fields and
never call back out through an adapter handle, so a borrow taken by
`NodePeerHandle::poll`/`send` is never re-entered. The poll borrow
*is* held across the blocking `connection.poll(timeout)` (the peer
connection lives inside the cell, so the read happens under the
borrow) -- this is safe precisely because the tier is single-threaded
and `!Send`: while the consumer is blocked in the client call no
other borrow of the cell can occur. (A concurrent-Node redesign
would have to drop the borrow across the read; see the revisit
trigger below.)

### 3. Real signatures, and the `Rpc::self_pid` prerequisite

The original `start_rpc(&self, spawn_negotiated) -> (Rpc, Pid)`
named no peer; a Node is multi-peer. The corrected surface:

```rust
impl Node {
    pub fn start_rpc(&mut self, peer: &NodeName, spawn_negotiated: bool)
        -> Result<(Rpc, NodePeerHandle, Pid, Mailbox), NodeError>;

    pub fn start_process_info_blocking(&mut self, peer: &NodeName)
        -> Result<(ProcessInfoBlocking<NodePeerHandle>, Pid, Mailbox), NodeError>;
    // ... one per family; `spawn_negotiated` derived from the
    //     peer's negotiated DFlags for the `-live` families ...
}
```

Changes from the original: `peer: &NodeName` added; fallible
(the peer may not be connected -- `NodeError::PeerNotConnected`);
the allocated `Mailbox` returned alongside the `Pid` (the
constructor already creates it). `start_rpc` returns the
`NodePeerHandle` too, since a bare `Rpc` has no adapter to drive;
the `-live` families bundle handle + rpc inside the client, so
they return only `(Client, Pid, Mailbox)`.

**Prerequisite (`erly-rpc`, layer 4, additive): `Rpc::with_self_pid`.**
`Rpc::new` synthesises `self_pid` from a process-global
`NEXT_RPC_INSTANCE` counter (`state.rs:352`); there is no way to
bind it to a Node-allocated pid. ADR 0022/0024's promise that the
Node-bound pid is "real" for peer-side `process_info` and
`group_leader`-based IO routing is therefore **unmet by the
current `Rpc`** -- the wire `from`/`group_leader` is an
instance-counter pid the Node never registered. The buildout adds
`Rpc::with_self_pid(local, spawn_negotiated, self_pid)` so the
Node-bound path sets `Rpc::self_pid == allocate_client_pid()`'s
pid, making the wire identity a real registered pid and the
split-routing key (`self_pid`) coherent.

### 4. `allocate_client_pid` placement

`allocate_client_pid` is a composite over the process registry
*and* the mailbox manager (allocate a pid, create its mailbox), so
it lives on `NodeCore`, not on `ProcessRegistry` alone (the
registry cannot see the mailbox manager). `MailboxManager` gains an
`unsubscribe` for the client-drop path (`impl Drop for
NodePeerHandle` unregisters the pid). `docs/crates/erly-node-blocking.md`'s
"the registry exposes `allocate_client_pid()`" is corrected to
name `NodeCore`.

### 5. Scope correction

`erly-cover-blocking` is borrow-based (`&mut Adapter`, like
`erly-cluster::Session`), not an owned-adapter `XLive`; it has no
`with_adapter(A, Rpc, PeerInfo)` seat and is **out of scope** for
`start_X` (consistent with this ADR's existing exclusion of
`Session`). The `start_X` sweep covers `erly-rpc` and the
owned-adapter `-live` families only.

## Implementation status

**Sweep complete.** The Node-bound construction primitive
(`NodePeerHandle` in `crates/erly-node-blocking/src/client_host.rs`)
and its shared helper (`Node::start_client_parts` in
`crates/erly-node-blocking/src/node.rs`) are shipped, and every
owned-adapter `-blocking` capability family enumerated in this
ADR's *Scope* section now has a shipped `Node::start_X_blocking`
method on `erly-node-blocking`. The canonical pattern -- allocate a
local pid via `NodeCore::allocate_client_pid`, bind the
`NodePeerHandle` to the peer entry, wrap with the family's
`with_adapter`, return `(Client, Pid, Mailbox)` -- is uniform across
the surface. The two pilots remain instructive:

- `Node::start_rpc` -- the canonical entry point for the
  multi-family adapter-sharing case named in ADR 0024; its return
  shape `(Rpc, NodePeerHandle, Pid, Mailbox)` includes the handle
  because a bare `Rpc` has no adapter to drive.
- `Node::start_process_info_blocking` -- the representative
  phase-9.5 `-blocking` family, demonstrating the
  `with_adapter`-wrapping pattern (`(Client, Pid, Mailbox)` return
  shape) every other family inherits.

The complete shipped surface: `Node::start_rpc`,
`Node::start_app_runtime_blocking`, `Node::start_code_blocking`,
`Node::start_cprof_blocking`, `Node::start_eprof_blocking`,
`Node::start_file_blocking`, `Node::start_fprof_blocking`,
`Node::start_global_blocking`, `Node::start_instrument_blocking`,
`Node::start_msacc_blocking`, `Node::start_net_kernel_blocking`,
`Node::start_pg_blocking`, `Node::start_port_info_blocking`,
`Node::start_process_info_blocking`, `Node::start_supervisor_blocking`,
`Node::start_sys_blocking`, `Node::start_system_info_blocking`,
`Node::start_trace_blocking`. New owned-adapter `-blocking`
families adopt the same `Node::start_X_blocking` shape from day
one.

The tokio sibling now applies the same decision through
`erly_node_tokio::NodeClientAdapter`. Each
`Node::start_X_tokio` method allocates a real pid and
`AsyncMailbox`, gives the client a private inbound RPC route over
the Node's existing peer task, and returns
`(Client, Pid, AsyncMailbox)`. Ordinary messages and peer-side IO
continue to the mailbox; alias, spawn, and monitor replies reach
the client's `Rpc`. Adapter drop and peer disconnect both run
normal process teardown. The complete tokio family inventory is
maintained in `docs/crates/erly-node-tokio.md`; new owned-adapter
tokio families adopt that shape from day one.
