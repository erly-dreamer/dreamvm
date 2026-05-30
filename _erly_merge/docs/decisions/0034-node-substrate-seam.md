# 0034: The `NodeSubstrate` seam (host crates generic over the substrate)

Status: Accepted
Date: 2026-05-30

Amends ADR 0031.

Accepted: the `erly-node-substrate` trait crate, `impl NodeSubstrate for
Node` on `erly-node-blocking`, and the de-risking spike (since graduated
to `erly-node-substrate-conformance`) have landed. The spike drove one
generic host (`EchoHost`) unchanged over both `erly-node-blocking`'s real
`Node` and an in-memory foreign-scheduler stub -- no host operation
resisted the non-blocking trait shape, so the seam is proven. The open questions are
resolved in the scope doc (value types lifted here + re-exported by the
Node crates; `Mailbox` stays an associated type with `SubstrateEvent` as
the fed-in event contract; timers deferred to the first host that needs
them; `self_pid` dropped -- hosts allocate and store their own pid). The
remaining work is retrofitting the already-built host fleet onto the
trait, sequenced in `docs/process/plan.md`.

## Context

ADR 0031 established the host-crate family
(`erly-supervisor-host-{blocking,tokio}`, `erly-genserver-{blocking,tokio}`,
`erly-code-host-*`, `erly-io-host-*`, `erly-net-kernel-host-*`,
`erly-global-host-*`, `erly-pg-host-*`, `erly-erpc-host-*`): the
server-side counterparts to the capability-client crates, where peers
call us for a protocol's services. Each host composes on top of a Node,
holds mutable state (registries, group memberships, supervision trees),
and replies to peer queries via the Node's mailbox / `reply_gen_call`
primitives.

As specified today, the host crates take a **concrete `&mut Node`** --
`erly-node-blocking`'s `Node`, whose `NodeCore` is `Rc<RefCell<…>>` and
therefore `!Send`. The already-built host crates bind to it directly:
`SupervisorHost::with_node(&mut Node, …)`,
`spawn_genserver::<G>(node, …)`, `PgHost::with_node(&Node, scope)`. The
tokio siblings bind to `erly-node-tokio`'s `Node` the same way.

This breaks erly's own stated BYO-runtime promise at the host tier.
`06-concurrency-direction.md`'s Audience section names DREAM's exact
profile as a target consumer:

> **Custom BEAM-equivalent runtimes in Rust.** Authors building their
> own actor system, scheduler, or OTP-equivalent in Rust who need to
> speak Erlang distribution as their inter-node protocol. They bring
> their own scheduler and process model; they consume erly's sans-io
> codecs and state machines without inheriting a runtime.

A consumer of that profile -- a Rust BEAM VM with its own scheduler,
process table, reduction model, and cooperative trap/resume convention
-- cannot consume `erly-supervisor-host` or `erly-genserver` as written,
because doing so would force `erly-node`'s process model on top of its
own. The whole value of the OTP-service host logic (supervisor restart
strategies, the gen_server callback model, the pg overlay protocol) is
locked behind a concrete Node it does not want.

The host logic itself is *not* Node-specific. A supervisor restart
strategy is "on a child DOWN, terminate-and-restart this set of
children in this order, charge intensity, escalate on overflow." That
algorithm needs to *spawn*, *monitor*, *exit*, *reply* -- a small set of
coarse operations -- but it does not care whether those operations land
in an `Rc<RefCell<NodeCore>>`, an `Arc<Mutex<NodeCore>>`, or a foreign
VM's process table. The dependency on concrete `Node` is incidental, not
essential.

## Decision

**erly's OTP-service host logic becomes generic over a `NodeSubstrate`
trait, not bound to concrete `erly-node`.** Both
`erly-node-{blocking,tokio}` implement the trait; a foreign cooperative
scheduler (DREAM) implements it; the host crates target the trait.

### Shape: sans-io applied to the process substrate

The host crates already follow a consumer-driven, effect-emitting shape:
the consumer calls `Node::poll` (or the async equivalent), drains the
mailbox, and feeds each `MailboxEvent` / `NodeEvent` into the host's
`handle_mailbox_event` / `drive_retries`. The host never blocks on a
network read itself; *waiting* is the driver's job. This is sans-io,
lifted from the byte stream onto the process substrate.

`NodeSubstrate` makes that explicit by exposing **only non-blocking
operations** -- the state mutations the host logic performs. **All
*waiting* stays driver-supplied.** The trait carries no `recv`, no
`poll(timeout)`, no `await`: the consumer polls its own substrate and
feeds the resulting events into the host. One **synchronous** trait then
serves all three runtime shapes, because none of the three express
waiting through the trait:

- **`erly-node-blocking`** (driver blocks): the consumer calls
  `node.poll(timeout)`, which blocks on `select(2)`; events come back;
  it feeds them into the host. The trait ops are direct `NodeCore`
  mutations.
- **`erly-node-tokio`** (driver awaits): the consumer `await`s the
  async mailbox / accept loop; events arrive; it feeds them into the
  host. The trait ops mutate the actor's / `Arc<Mutex>`'s state.
  Because the trait itself is non-blocking, an async driver satisfies
  it without the trait being `async` -- the `await` lives in the
  consumer's loop, not behind a trait method. (A host crate whose
  *callbacks* are async -- e.g. `erly-genserver-tokio`'s
  `handle_call` -- keeps that asyncness in the callback trait, not in
  `NodeSubstrate`; the substrate ops it calls to reply are still
  synchronous mutations.)
- **A BYO cooperative scheduler (DREAM)** (driver yields): the VM's
  scheduler runs the host logic on the owning thread, yields to other
  processes at reduction boundaries, and feeds mailbox events when they
  land. The trait ops map onto the VM's process table; DREAM
  additionally charges reductions / yields *inside its impl*, invisible
  to the host. `erly-node`'s impl is a no-op on that axis.

The trait never blocks or awaits, so one sync definition is correct for
all three. This is the load-bearing design choice: a trait that tried to
own the wait would need an async variant (function-colour split) and
would defeat the cooperative-scheduler consumer entirely.

### Operation surface

The surface is the coarse per-message / per-lifecycle operation set the
host crates already call on `erly-node-blocking` (the implementer reads
the real `erly-node` API at build time to finalize signatures; the list
below is the enumerated surface, drawn from
`docs/crates/erly-node-blocking.md`'s Public surface and the
already-built host crates):

- **Identity / allocation:** `self` (the host's own pid),
  `local_pid` / `local_ref` (`Node::local_pid` / `local_ref`).
- **Spawn:** `spawn_local` / `spawn_local_named` -- allocate a local pid
  (optionally registered under a name atomically), returning a mailbox
  handle. (`erly-genserver-blocking` already names `spawn_local_named`;
  it surfaces as a Node API extension under ADR 0031's "Required Node
  API extensions.")
- **Send:** `send` (`SendTarget`: local pid, remote pid, local name,
  remote `{name, node}`, `AliasRef`) and the registered-name send it
  subsumes (`send_reg`).
- **Monitor / link:** `monitor` / `demonitor`,
  `link` / `unlink` (`MonitorTarget` / `LinkTarget` from
  `erly-symbols`).
- **Exit:** `exit(to, reason)`.
- **Name registry:** `register` / `unregister` / `whereis`
  (`register_name` / `unregister_name` / `whereis`).
- **Timers:** `start_timer` / `cancel_timer` -- the host-side timer
  surface gen_server timeouts and supervisor `try_again_restart`
  back-off need. (Not yet on the blocking Node surface; lands as a Node
  API extension when the first host needs it, per ADR 0031.)
- **gen_call reply:** `reply_gen_call(envelope, reply)` and the
  `Send + Sync` `reply_handle()` side-channel
  (`NodeReplyHandle::reply_spawn_request` / a gen-call analogue) for
  deferred replies (ADR 0023).
- **The `MailboxEvent` delivery model:** the *driver-supplied* events
  the host consumes -- `Message`, `Exit`, `MonitorDown`, `NodeUp`,
  `NodeDown`, and the ADR-0031 gen_call / sys-message enrichments
  (`GenCall { envelope }`, `SysCall { … }`). Crucially these are *fed
  in* by the consumer's loop; the trait does not own a `recv` that
  produces them.

Associated types absorb the runtime-specific pieces the host treats
opaquely: the mailbox handle, the reply handle, and the error type. The
host names them by trait-bound, never by concrete type.

### Why this aligns with erly's stated direction

This is not a new audience; it is the *existing* host tier honouring the
audience erly already committed to. ADR 0029's "what the BYO-scheduler
consumer gets for free" already grants codec consumers the wire shape as
the public API. ADR 0031's host tier silently revoked that promise by
binding to concrete `Node`. `NodeSubstrate` restores it: the
host-service logic becomes a third thing a BYO-runtime consumer gets for
free, alongside the codecs and the protocol state machines.

### Performance: effectively nil

The trait covers coarse-grained per-message / per-lifecycle operations,
**not** the VM hot path. Instruction dispatch, the reduction loop, term
packing -- those are DREAM-owned and never cross this seam.
`NodeSubstrate` ops fire once per spawn, once per monitor, once per
message reply: events already dominated by process allocation and term
copying.

- **Built as generics** (`H: SupervisorHost<S: NodeSubstrate>`), it
  monomorphizes to zero dispatch overhead -- the same code the concrete
  `&mut Node` calls compile to today.
- Even **`dyn NodeSubstrate`** would be lost in the noise: one vtable
  indirection per coarse op against a backdrop of allocation + ETF
  copy.
- Called **single-threaded on the owning thread** -- matching both
  `erly-node-blocking`'s `!Send` `Rc<RefCell<…>>` model and DREAM's
  single-scheduler-per-node model -- so the trait forces no locking the
  concrete path did not already pay.

### Why now (cheap), why never-again (retrofit cost)

The OTP-service hosts past the in-progress few are **not built yet**
(erly Waves 5-9, mostly `anticipated`). Writing them generic-over-the-
trait from day one costs nothing extra: there is no fleet to retrofit.
The host design is already consumer-driven / effect-emitting, so the
seam is a mechanical lift of `&mut Node` calls onto `&mut impl
NodeSubstrate` -- the operation surface is already enumerated in the host
scope docs.

The only retrofit cost is:

1. `erly-node-blocking` (and `erly-node-tokio`) **implement** the trait
   -- thin, since they already have most operations (the sends,
   monitors, links, exit, register/whereis, `reply_gen_call` /
   `reply_handle`, pid/ref allocation). The genuinely new Node surface
   is small: `spawn_local` / `spawn_local_named` (today only
   `local_pid` + `register_name` exist) and `start_timer` /
   `cancel_timer` (not on the surface yet) -- both already flagged as
   "Required Node API extensions" in ADR 0031.
2. The **already-built** hosts re-target the trait:
   `erly-genserver-blocking`, `erly-supervisor-host-blocking`,
   `erly-pg-host-{blocking,tokio}`, `erly-global-host-*`,
   `erly-erpc-host-*` (whichever have landed). Mechanical.

And **pre-1.0 / zero users / nothing on crates.io means no backcompat
obligation whatsoever** (`06-concurrency-direction.md` Backcompat
posture; AGENTS.md Pre-1.0). The seam is done right, now, with no compat
shims -- rather than retrofitted onto a frozen host fleet later, which
would be the expensive version of this same change.

### Placement: a Wave-5 prerequisite

The seam lands **before** the first OTP-service host
(`erly-supervisor-host-blocking` / `erly-genserver-blocking`, currently
Wave 5). The trait crate and the de-risking spike are a Wave-5
prerequisite, ahead of the host-tier-1 buildout. Already-built hosts
re-target the trait as part of the same prerequisite work.

### De-risking spike (before the fleet is committed)

1. Define `NodeSubstrate` (the operation surface above).
2. Implement it for `erly-node-blocking` (thin -- it has every op).
3. Write one trivial gen_server host against the trait (init, one
   `handle_call`, reply).
4. Drive that *same, unmodified* host loop from **(a)** `erly-node-blocking`
   and **(b)** a minimal foreign-scheduler stub (a hand-rolled
   `NodeSubstrate` impl with an in-memory process table and a
   fed-in event queue -- the DREAM shape in miniature).

One host loop, unchanged, on both substrates = the abstraction is
proven. If the spike surfaces a host operation that resists the
non-blocking-trait shape (something that genuinely needs to wait inside
the trait), that is the signal to revisit *before* the host fleet is
committed to the seam -- which is exactly why the spike precedes the
fleet.

### Anti-relapse obligation

Because there is no compat cost and the failure mode is silent
relapse-to-concrete-`Node`, explicit guidance is threaded into **every
anticipated host scope doc** (`erly-supervisor-host-{blocking,tokio}`,
`erly-genserver-{blocking,tokio}`, `erly-code-host-*`, `erly-io-host-*`,
`erly-net-kernel-host-*`, `erly-global-host-*`, `erly-pg-host-*`,
`erly-erpc-host-*`), the **concurrency-buildout-plan**, and the
**roadmap**: hosts **must** be generic over `NodeSubstrate`, never bound
to concrete `erly-node`, with a pointer to this ADR. The eventual
implementer reads it before binding to a concrete Node and re-creating
the situation this ADR fixes.

## Consequences

- A new layer-7-or-below sans-io trait crate, **`erly-node-substrate`**,
  holds the `NodeSubstrate` trait and its associated-type bounds (see
  its scope doc). The host crates depend on it; `erly-node-{blocking,
  tokio}` and foreign runtimes implement it. Placed *below* the Node
  crates so both Node siblings and the hosts can depend on it without an
  upward edge (layer chosen at build time against the real dep graph;
  the scope doc proposes layer 6 -- below Node at 7, above the protocol
  tier).
- ADR 0031's `with_node(&Node, …)` host-construction pattern generalises
  to `with_substrate(&mut impl NodeSubstrate, …)`. ADR 0025's
  `Node::start_X` rule for *capability clients* is unaffected -- that is
  a different axis (clients calling out, not hosts).
- The host crates gain a generic parameter. Their scope docs name the
  bound; their public types carry it. Pre-1.0, this churn is free.
- `erly-node-{blocking,tokio}` gain a small `impl NodeSubstrate` each
  -- the only retrofit on the Node side.
- DREAM (and any future BYO-runtime) consumes the host-service logic by
  implementing one trait, mapping the coarse ops onto its own process
  table and charging reductions inside the impl. This realises the
  pure-Rust-DREAM north star
  (`06-concurrency-direction.md` audience #2): erly's OTP-service hosts
  on `NodeSubstrate` + a VM substrate.
- The seam does **not** reach the VM hot path. Reduction loops,
  instruction dispatch, and term packing stay entirely consumer-owned.

## Alternatives considered

- **Leave hosts bound to concrete `Node`** (status quo). Rejected: it
  silently revokes the BYO-runtime promise at the host tier and forces a
  retrofit later -- exactly the expensive version of this change, paid
  after the host fleet has frozen rather than before it is built.
- **An `async` `NodeSubstrate` trait.** Rejected: it would force a
  function-colour split (sync vs async trait variants, the
  `trait-variant` dance the adapter tier needs) and defeat the
  cooperative-scheduler consumer, whose "wait" is a yield, not an
  `await`. Keeping *waiting* in the driver lets one sync trait serve all
  three runtimes -- the whole point.
- **Per-host bespoke traits** (each host defines its own substrate
  abstraction). Rejected: it scatters the same coarse operation set
  across N definitions and makes a BYO-runtime implement N traits to get
  the host fleet. One substrate trait, implemented once per runtime.
- **A `dyn NodeSubstrate` object-safe-only design.** Not required:
  generics monomorphize to zero overhead and the ops are coarse enough
  that `dyn` would also be free. The trait is written object-safe where
  cheap, but consumers default to the generic form.

## References

- ADR 0031 (host crates for local protocol participation) -- amended
  here; the host fleet this seam re-targets.
- ADR 0028 (async runtime strategy) -- the blocking + tokio Node pair
  the seam abstracts over.
- ADR 0029 (capability triplet) -- "what the BYO-scheduler consumer gets
  for free"; this ADR extends that to host-service logic.
- ADR 0023 (consumer-controlled deferred replies) -- the
  `NodeReplyHandle` side-channel the trait surfaces.
- ADR 0025 (`Node::start_X` for Node-bound clients) -- a different axis;
  unaffected.
- `docs/design/06-concurrency-direction.md` -- audience (custom
  BEAM-equivalent runtimes), backcompat posture, host-tier strategy.
- `docs/crates/erly-node-substrate.md` -- the trait crate scope doc.
- `docs/crates/erly-node-blocking.md` -- the real Node API the
  operation surface is finalized against.
