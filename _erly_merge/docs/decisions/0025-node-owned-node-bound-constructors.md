# 0025: Node-owned constructors for Node-bound client-state machines

Status: Accepted
Date: 2026-05-19

## Context

ADR 0022 introduced the **standalone** vs **Node-bound**
constructor pattern for client-style crates (`rizer-rpc` and the
phase-9.5 `-live` wrappers). ADR 0024 made the Node-bound
constructor the canonical multi-family adapter-sharing entry
point and named its anticipated signature uniformly as
`XLive::with_node(&Node, ...)`.

The signature as written cannot live in the client crate. The
crates that own the standalone constructors are layer 4
(`rizer-rpc`) or layer 5 (the `-live` wrappers); `rizer-node` is
layer 7. `cargo xtask check-layers` forbids upward deps, and
Cargo would refuse the cycle besides (`rizer-node` already
depends on `rizer-rpc` and -- once the Node-bound surface lands
on each family -- will depend on every `-live` crate too).

ADR 0024's *Implementation sequencing* section explicitly
deferred the resolution:

> The layer rule decides at implementation time whether
> `with_node` lives in a module gated by a `node` feature, in a
> sibling `rizer-X-live-node` crate, or behind a transitive dep
> that the layer-checker permits.

Wave 4 has shipped `rizer-node` at `ready (v0.1)`. The first
Node-hosted consumer surface (the `rizer-tools` operator tool's
multi-family RPC need, UW-022 in its wishlist) is the forcing
function ADR 0022 named. The deferred question is now in the
critical path: every `-live` crate's scope-doc declaration of
`XLive::with_node(&Node, ...)` is aspirational until this is
resolved, and the next phase of buildouts cannot ship that
constructor under any signature.

The three options ADR 0024 enumerated:

1. **Feature-gated dep.** `rizer-rpc` (and each `-live` crate)
   declares an optional `node` feature that pulls in
   `rizer-node`, gating the `with_node` constructor behind it.

2. **Sibling `rizer-X-live-node` adapter crate per family.** A
   new layer-7 crate per client family, each exposing a thin
   constructor that builds the underlying `XLive` from a Node
   handle plus the family's existing `with_adapter` entry point.

3. **Move the entry point onto `Node`.** `Node::start_rpc(...)`
   and a `Node::start_X_live(...)` method per live family,
   living in `rizer-node` and importing the relevant client
   crate as a normal downward dep.

## Decision

**Option 3.** The Node-bound entry point for every client-style
crate lives on `rizer-node` as a `Node::start_X` method.

The canonical signature for `rizer-rpc`:

```rust
impl Node {
    pub fn start_rpc(
        &self,
        spawn_negotiated: bool,
    ) -> (Rpc, Pid);
}
```

The canonical signature for each `-live` family
(`rizer-process-info-live`, `rizer-system-info-live`, etc.):

```rust
impl Node {
    pub fn start_process_info_live(&self) -> (ProcessInfoLive, Pid);
    pub fn start_system_info_live(&self) -> (SystemInfoLive, Pid);
    // ... one per family per the ADR 0024 scope list ...
}
```

Each method allocates a fresh local pid from the Node's
`ProcessRegistry` (the `allocate_client_pid` primitive named in
`docs/crates/rizer-node.md`), wires the client state machine to
the Node-owned adapter borrow (whose exact shape -- `&mut
Adapter`, `Rc<RefCell<...>>`, typed handle -- is settled in the
`rizer-node` buildout per ADR 0024 and is internal to
`rizer-node`), and returns the configured client plus the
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
| `Node::start_rpc`                | `rizer-node`   | 7     | Node-bound, shared adapter       |
| `Node::start_X_live`             | `rizer-node`   | 7     | Node-bound, shared adapter       |

The reader of `rizer-rpc`'s scope doc sees two constructors on
`Rpc` (`new`, `with_adapter`) and an *Entry points* cross-
reference noting that the Node-bound constructor lives in
`rizer-node` as `Node::start_rpc`. The reader of `rizer-node`'s
scope doc sees the full Node-bound construction surface
(`start_rpc` plus one method per `-live` family) in one place.

### Scope

This ADR governs every client-style crate ADR 0022 and ADR 0024
cover:

- `rizer-rpc` -- `Node::start_rpc`.
- All 15 `-live` wrappers ADR 0024 enumerated -- one
  `Node::start_X_live` method per crate.
- New `-live` crates landing in subsequent waves
  (`rizer-port-info-live`, `rizer-code-live`,
  `rizer-file-live`, `rizer-cover-live`) -- same pattern from
  day one, declared in their scope docs.

`rizer-cluster::Session` is borrow-based today
(`Session::new(&mut Rpc, &mut Adapter)`) and is not a client-
style crate; this ADR does not change its constructor shape.
ADR 0024's note that a Node-aware `Session` ergonomics layer may
earn its place later still stands; if it does, it follows the
same `Node::start_session` pattern.

## Consequences

- **One crate change for the full sweep.** Adding the
  `start_X` surface lands as a sequence of `rizer-node`
  patches (one per family, each adding a downward dep on the
  relevant client crate and a thin shim that calls the
  family's `with_adapter`). No new crates, no per-family
  feature flags, no cycle.

- **`rizer-node` grows ~16 constructor methods.** Each is a
  short shim: allocate a pid, borrow the adapter, hand both to
  the family's `with_adapter`. The methods share a common shape
  (`-> (XLive, Pid)`); the file that hosts them is a manifest
  of "what client families this Node can host." This is the
  intended cohesion: the Node *is* the host, and the surface of
  hostable client families belongs to it.

- **Scope-doc framing shifts.** Every client crate's *Entry
  points* section names two constructors on the type itself
  (`new`, `with_adapter`) and cross-references the Node-bound
  constructor as `rizer_node::Node::start_X`. The
  `XLive::with_node(&Node, ...)` declarations currently in 15
  `-live` scope docs and in `docs/crates/rizer-rpc.md` are
  reworked to point at `Node::start_X` instead. The wider
  `with_node` naming convention ADR 0024 introduced as a verb
  on the client type retires in favour of `Node::start_X` as a
  method on the host.

- **Reader experience: discoverability.** The reader of
  `rizer-rpc::Rpc` does not see the Node-bound constructor on
  the type; they see it called out in the scope doc and the
  type-level rustdoc comment. The trade-off is real but small:
  the alternative (option 2, sibling crates) would also force
  the reader to discover the constructor in a sibling crate,
  and option 1 (feature gate) was non-starter. The cross-
  reference is the right cost to pay for keeping the layer
  rule strict.

- **`Adapter` borrow primitive lives in `rizer-node`.** Since
  every Node-bound constructor is now a Node method, the
  adapter-borrow shape (whether `Node` exposes `&mut Adapter`,
  an `Rc<RefCell<...>>`, or a typed handle) is fully internal
  to `rizer-node`. Each `start_X` method picks the shape that
  fits its call. The decision ADR 0024 deferred to "the
  rizer-node buildout" lands inside the same crate that hosts
  the methods.

- **No backcompat impact.** The `with_node` constructors named
  in scope docs across the project have not shipped on any
  crate. The scope-doc rewrite is documentation only; the
  rizer-node implementation surface lands when the first
  consumer (the rizer-tools operator tool) asks for it.

- **Shapeless-crate non-goal honoured.** The CLAUDE.md non-
  goal of "shapeless new crates" (no articulable responsibility,
  no consumer profile) is the deciding factor against option 2.
  Sixteen `rizer-X-live-node` thin-shim crates would be exactly
  the kind of crate the non-goal names.

- **Test discipline unaffected.** Unit tests for `start_X`
  live in `rizer-node`'s test suite, exercising a real Node
  end-to-end against `MockAdapter`. The client crate's own
  unit tests continue to cover the standalone and
  `with_adapter` paths without depending on `rizer-node`.

## Alternatives considered and rejected

- **Feature-gated dep (option 1).** Dead on arrival. A `node`
  feature on `rizer-rpc` that pulls in `rizer-node` is a Cargo
  cycle: `rizer-node` already depends on `rizer-rpc`. Even if
  the cycle were resolvable (e.g. by carving out
  `rizer-node-trait` for the borrowed primitives),
  `xtask check-layers` rejects the upward dep regardless of
  feature gating -- the layer rule is dep-graph-based, not
  cfg-conditional. ADR 0024's enumeration kept this option for
  completeness; closing the deferred question requires naming
  it dead.

- **Sibling `rizer-X-live-node` adapter crate per family
  (option 2).** Works on the layer-rule axis. Fails on the
  shapeless-crate non-goal: each new crate would be a single-
  file constructor shim with no independent responsibility, no
  oracle, no consumer profile distinct from the underlying
  `-live` crate. Sixteen of those crates would multiply the
  Cargo.toml / scope-doc / gate-walking overhead across the
  workspace for no concept the reader recognises. The
  "shapeless new crates" non-goal names this exact pattern.

- **Trait-based inversion** (a `NodeHost` trait in `rizer-rpc`
  implemented by `rizer-node`). The client crate would own the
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
  directly. Rejected because the standalone shape of `rizer-rpc`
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

- `docs/crates/rizer-rpc.md` -- replace the
  `Rpc::with_node(&Node, ...)` declaration with a cross-
  reference to `Node::start_rpc`. The *Node-bound* paragraph
  stays; only the constructor name and host crate change.
- `docs/crates/rizer-node.md` -- add the `start_rpc` plus
  `start_X_live` family to the *Hosting client-state machines*
  section as the canonical Node-bound construction surface.
- The 15 existing `-live` crate scope docs -- each replaces
  its `XLive::with_node(&Node, ...)` declaration with the
  `Node::start_X_live` cross-reference. The *Node-bound*
  framing in the *Consumer profiles* section stays; only the
  constructor location changes.

The rizer-tools wishlist entry (UW-022) is rewritten as part
of the same pass, since the closing of that wish depends on
the `Node::start_X` surface, not on a per-crate `with_node`
constructor.

## References

- **ADR 0017** -- phase-9.5 sans-io / -live split; introduced
  the per-family `-live` crates this ADR governs.
- **ADR 0022** -- introduced standalone vs Node-bound
  constructors for client-style crates. This ADR resolves the
  layer-rule placement of the Node-bound half.
- **ADR 0024** -- named `with_node` as the canonical multi-
  family adapter-sharing entry point and deferred the layer-
  rule resolution to "the rizer-node buildout." This ADR
  closes that deferred question.
- **ADR 0001 / ADR 0009** -- the layer rule (same-layer DAGs
  allowed, upward deps rejected) the resolution is bound by.
- **CLAUDE.md "Non-goals"** -- the "shapeless new crates"
  entry that rules out option 2.
- **`docs/crates/rizer-node.md`** -- the host crate that gains
  the `start_X` surface.
- **`docs/stewardship/live-family-shape.md`** -- the shared
  shape every `-live` crate follows; gains the Node-bound
  cross-reference clarification in the scope-doc sweep.
