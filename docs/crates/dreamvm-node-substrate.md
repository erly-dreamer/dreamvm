# dreamvm-node-substrate

Status: in progress (ADR 0015). C1-C8 + C10 + C11 landed: the push-only
  `DreamSubstrateTx` (the `NodeSubstrate` impl) + the `HostOp` wire enum +
  `reply_gen_call` term construction (C1); the scheduler `drain_host_ops`
  (C2); the file-host drive task + `file_server_2` (C3); the real-`.beam`
  round-trip (C4); the shared `Arc<PidGenerator>` (C6); the io host's
  `HostOp::Send { from }` widening (C8). **C5 (the conformance hook)
  landed:** `tests/conformance.rs` runs `DreamSubstrateTx` against erly's
  `erly-node-substrate-conformance` battery end to end (a real `Scheduler` +
  Tx, every op round-tripping through the real `drain_host_ops`, read-back
  from the authoritative `ProcessTable`, and a signal pump mirroring the
  interpreter's `drain_signals`). **C10 (the global host) landed the
  `SubstrateQuery` authoritative-read hatch** -- a request/reply channel
  (`SubstrateQuery::{IsProcessAlive, Whereis}` + a `std::mpsc` one-shot
  reply) the scheduler answers under `&mut ProcessTable` in a new
  `drain_substrate_queries` step; `DreamSubstrateTx::with_query` wires it so
  `is_process_alive` / `whereis` round-trip the authoritative table instead of
  the push-only snapshot (proven by `tests/substrate_query.rs`, which returns
  liveness/whereis the snapshot would get wrong). Both C5 gaps are now
  RESOLVED (creation-blind `is_local_pid` earlier; name-target monitor DOWN
  object + noproc by C10's `monitor_by_name` /
  `deliver_immediate_named_down`); the conformance battery's two name-target
  scenarios are re-enabled. `dreamvm-sched` + `erly-node-substrate-conformance`
  are dev-dependencies (the consumer-side `sched` edge is dev-only,
  check-layers-exempt, exactly as C3's host-runtime -> sched dev edge).
  **C11 (net_kernel) landed the nodeup/nodedown forwarding seam:** the shared
  sentinel-tag contract `NODEUP_FORWARD_SENTINEL` / `NODEDOWN_FORWARD_SENTINEL`
  lives here (both the scheduler producer and the host consumer depend on this
  crate, so the tags cannot drift); the scheduler's dist `NodeUp`/`NodeDown`
  drain forwards a `{'$nodeup', Node}` / `{'$nodedown', Node, Reason}` sentinel
  into the registered `net_kernel` host mailbox, additive to the existing
  emulator `monitor_nodes` fan-out.
  **C12 (supervisor/gen_server) LANDED as a convergence-VALIDATION chunk, not a
  host on this seam:** the scope determination is that `supervisor`/`gen_server`
  are pure-Erlang OTP *behaviours* that already run as loaded `.beam` on DREAM's
  interpreter (via spawn_link / monitor / link / trap_exit), so the seam is for
  the SERVICE hosts (file / code / io / global / net_kernel / erpc), NOT these
  user-facing behaviours. The payoff is the real-`.beam` proof that DREAM runs
  them faithfully -- `c12_sup_gen_server_driver` (supervisor + child gen_server,
  start -> call -> kill -> restart -> call, green vs OTP 29.0.1; the
  `c12_supervisor_gen_server_convergence_end_to_end` test in
  `crates/dreamvm/src/lib.rs`). A future Rust-native supervised service would
  link erly's `erly-supervisor-host-core` / `erly-genserver-core` onto
  `DreamSubstrateTx` with no new seam capability, consumer-gated. C9 (erpc)
  LANDED -- the C-series closer: `HostOp::SpawnReply` widened with `requester`,
  `reply_spawn_request` is the 3-arg form (erly `reply_spawn_request(requester)`
  merge), the C2 drain routes to the real requester (sentinel deleted), and
  `dreamvm-host-runtime::SupervisedErpcHost` drives erly's `ErpcHost`.
  **v0.7 native-callback-into-BEAM:** `HostOp::ApplyMfaNative { token, module,
  function, args }` -- the native sibling of the KA-3 `HostOp::ApplyMfa`. A
  native Rust op (rustls TLS hook, dist coordinator's custom `epmd_module`
  dispatch, socket resolver) applies an Erlang fun/MFA on the VM and resumes
  with the ETF outcome via a one-shot channel (the scheduler-side sink +
  `NativeCallbackHandle` live in `dreamvm-sched`). It carries a `token`, not a
  device pid, because a one-shot sender cannot ride this `Clone + Eq` wire enum.
  See `docs/design/native-callback-into-beam.md`.
Milestone: v0.6 (the Rust-native application-controller convergence; ADR
  0011 north star)
Layer: 7 (finalized against the `layer_map`). It is the process-substrate
  adapter, pinned alongside `dreamvm-rust-process` by placement; its Cargo
  deps top out at `dreamvm-process` (6) downward, so it does NOT name
  `dreamvm-sched` (7) -- the scheduler DRAINS its `HostOp` channel (the
  consumer-side edge, the same way `dreamvm-host-runtime` avoids a
  `dreamvm-sched` edge by exposing a receiver the scheduler holds).

Off-VM eval and call requests use the bounded external ingress lane, while
their cancel-on-drop guards queue `CancelEval` on the same VM's trusted host-op
lane. A destructor therefore never waits for bounded capacity and cannot lose
cleanup when request ingress is saturated; the scheduler remains the sole
owner that unregisters the alias and kills an eval runner.

Trusted host effects use `HostOpSender`: an ordered `std::sync::mpsc` sender
paired with the VM's coalescing idle notify. A Tokio host may finish a callback
after the scheduler parks; the notify makes that reply visible within the next
loop trip rather than at the park timeout. Bare synchronous test drivers may
construct `DreamSubstrateTx` from a raw sender because they do not park.

`HostOp::Exit` carries the host's actual sender pid. Composite native processes
may also register a private controlled-exit route. The Rust supervisor bridge
uses it for nested trees: even an untrappable `kill` first disposes the owned
subtree, then publishes the nested supervisor's `killed` DOWN. Ordinary process
exits continue through the normal signal path.

## What this crate is (and why it is documented now, not built now)

The DREAM-side implementation of erly's `NodeSubstrate` trait: DREAM's
scheduler + process-table presented to erly's OTP-service host crates
(`erly-supervisor-host`, `erly-genserver`, `erly-code-host`, `erly-io-host`,
`erly-net-kernel-host`, `erly-global-host`, `erly-pg-host`, `erly-app-control`)
as the process substrate they run their logic against.

This is the **keystone seam** of the post-v0.5 north star (ADR 0011,
`docs/design/02-roadmap.md`, `docs/stewardship/erly-boundary.md`): the pure-Rust
single-binary DREAM = **erly's OTP-service hosts (on `NodeSubstrate`) + DREAM's
VM substrate.** When this seam exists and the erly hosts target it, the
Rust-native OTP services (supervisor / gen_server / `application_controller`
logic) live in erly and DREAM's bespoke `dreamvm-application` converges away
(it is temporary-pending-convergence, not a permanent fork).

It is documented now -- ahead of the crate -- because the *design* is settled
and the seam must be threaded into erly's anticipated host scope docs from day
one (the anti-relapse obligation: erly's hosts are written generic over
`NodeSubstrate` from the start, never bound to a concrete erly node, so there is
no fleet to retrofit). DREAM's half is the trait *impl*; capturing the what/why
here lets the eventual implementer build against a known shape. Per ADR 0005,
the scope doc precedes the dependents; this doc is that precedence.

## The problem the seam solves

erly's OTP-service host crates are (today) specified against a **concrete
`&mut Node`** -- erly's `erly-node-blocking`, whose `NodeCore` is
`Rc<RefCell<…>>` / `!Send`. That binds the host logic to one runtime and breaks
erly's own bring-your-own-runtime promise at the host tier: DREAM, which brings
its own scheduler and process model, cannot consume hosts bound to a concrete
erly node.

The decision (canonical brief §3, an erly ADR amending erly's host-tier ADR) is
that **erly's host logic becomes generic over a `NodeSubstrate` trait, not bound
to concrete `erly-node`.** Both `erly-node-{blocking,tokio}` and DREAM's
scheduler implement the trait; the host logic targets the trait.

## Shape (the design, for the implementer)

- **Sans-io applied to the *process* substrate.** The trait exposes only
  **non-blocking operations** (state mutations); **all *waiting* is
  driver-supplied.** The consumer polls and feeds mailbox events in -- exactly
  how erly's host scope docs already spec `handle_mailbox_event` /
  `drive_retries` + `node.poll(timeout)`. erly-node-blocking's driver blocks on
  recv; erly-node-tokio's awaits; **DREAM's yields to its cooperative scheduler
  (the K1 trap/resume convention) and feeds events when they land.** The trait
  itself never blocks or awaits, so one sync trait serves all three runtimes.

- **Operation surface (sketch; the implementer reads the real `erly-node` API to
  finalize):** `self` / pid alloc; `spawn_local` / `spawn_local_named`; `send` /
  `send_reg`; `monitor` / `demonitor`; `link` / `unlink`; `exit`; `register` /
  `unregister` / `whereis`; `start_timer` / `cancel_timer`; `reply_gen_call`;
  and the `MailboxEvent` delivery model (driver-supplied, not a blocking `recv`
  baked into the trait).

- **DREAM's impl additions.** DREAM maps "charge reductions / yield" onto its
  scheduler in its `NodeSubstrate` impl (the K1 reduction-accounting + trap
  hooks); erly-node's impl is a no-op there. The mailbox-event delivery folds
  into the scheduler's per-slot drain (the same place A7's socket delivery and
  ERLY-4's pg outbound already drain), and waiting maps to parking the process
  (the A4 idle-park / unpark contract).

- **Performance: effectively nil.** The trait covers coarse-grained
  per-message / per-lifecycle operations, NOT the VM hot path (instruction
  dispatch / reduction loop, which stays DREAM-owned and untouched). Built as
  generics it monomorphizes to zero dispatch overhead; called single-threaded on
  the owning thread (matches both erly-node's `!Send` model and DREAM's
  single-scheduler model), so no forced locking.

## Scope (when built)

- Implement erly's `NodeSubstrate` trait for DREAM's scheduler/process-table:
  the operation surface above, mapping each op onto the existing process-table /
  registry / timer / signal primitives DREAM already owns.
- Map waiting onto the scheduler: a host that "waits for a mailbox event" parks
  the hosting process (A4 contract) and is unparked when the scheduler drains
  the event into it (A7 / ERLY-4 drain shape).
- Map reduction charging + yield onto the host operations so an erly host driven
  on DREAM participates in DREAM's fairness model.
- Provide the wiring for an erly host (starting with the supervisor / gen_server
  hosts) to run unmodified on DREAM's substrate -- the de-risk spike (brief §3):
  one unmodified host loop driven from both erly-node-blocking and DREAM's
  scheduler proves the abstraction. (C5 landed the executable form of this
  proof: erly's `erly-node-substrate-conformance` battery -- the same one the
  erly nodes run -- runs against `DreamSubstrateTx` + the real scheduler drain
  in `tests/conformance.rs`.)

## Out of scope

### Out of domain

- **The trait definition itself.** `NodeSubstrate` is defined in erly (its
  host-tier crate); DREAM implements it. Identity types stay canonical in
  `erly-symbols` (ADR 0004).
- **The host logic.** supervisor / gen_server / `application_controller`
  semantics live in erly's host crates; this crate only supplies the substrate
  they run against.

### Sequenced-later (the pure-Rust variants)

These are documented-but-deliberately-deferred, with enough what/why to pick up
later -- not omissions:

- **Rust-native OTP services on this seam.** Once erly's hosts target
  `NodeSubstrate` and DREAM impls it, the Rust supervisor / gen_server /
  `application_controller` run on DREAM via erly's hosts. This is what lets
  `dreamvm-application` converge away. Sequenced after the v0.5 headline (which
  boots on the OTP path, ADR 0011) -- the headline does not need the seam.
- **Pure-Rust single-binary DREAM.** The Cargo-feature build that excludes the
  OTP-interp boot path (ADR 0011) and runs only the Rust-native controller on
  this seam. The single-binary distribution shape; sequenced post-convergence.
- **M:N vs 1:1 selectable process models.** The `rust-first-class` vision (pure-
  Rust + hybrid apps; native Rust processes getting the full BEAM treatment
  alongside interpreted BEAM processes). This seam is the substrate that makes a
  Rust OTP service a first-class scheduled DREAM process.

## Why v0.6

v0.5 boots on the **OTP path** (the real `application_controller.erl` via the
`.boot` executor, ADR 0011), which needs no `NodeSubstrate` seam -- it runs
interpreted BEAM. The seam is the convergence mechanism for the *Rust* path.
Building it is a coordinated erly + DREAM effort: erly's `erly-node-substrate`
seam now exists and host logic is generic over it; DREAM's impl is the
remaining gap. This is a v0.6 deliverable. The pre-1.0 no-backcompat posture
means it can land cleanly when sequenced rather than retrofitted.

## Dependencies (C1, concrete)

The two-half split (ADR 0015) keeps the impl half (`DreamSubstrateTx`) off
`dreamvm-sched`: the scheduler is the `HostOp` channel's consumer, not a
dependency. The C1 Cargo deps are:

- `dreamvm-process` (layer 6) -- the `PidGenerator` that backs `local_pid`
  and the `is_local_pid` node comparison.
- `dreamvm-etf` (layer 5) -- the `etf_to_dream` term conversion for reply /
  message payloads across the `erly_etf` <-> `dreamvm_term` boundary.
- `dreamvm-atom-table` (layer 5) -- the shared node `AtomTable` the
  conversion interns atoms into.
- `dreamvm-term` (layer 4) -- the in-VM `Term` / `Ref` / `Repr` the reply
  shapes are built from.
- `erly-node-substrate` -- the `NodeSubstrate` trait being implemented plus
  its value types (`GenCallEnvelope`, `SendTarget`, `SpawnResponse`, ...).
- `erly-symbols` -- canonical identity (`Pid` / `Ref` / `Atom`; ADR 0004).
- `erly-etf` -- the `erly_etf::Term` the trait ops speak.

The scheduler-side `HostOp` drain (C2) lives in `dreamvm-sched` (layer 7),
which depends *downward* on this crate to name the `HostOp` enum; the host
supervision (C3) lives in `dreamvm-host-runtime` (layer 8). Neither edge is
a dependency *of* this crate.

## Open questions

- ~~The exact `NodeSubstrate` operation surface.~~ Resolved in C1: the
  full trait is implemented against `erly-node-substrate`'s real surface
  (the `local_pid` / `local_ref` / `spawn_local{,_named}` / `terminate_local`
  / `send` / `monitor` / `demonitor` / `link` / `unlink` / `exit` /
  `register` / `unregister` / `whereis` / `is_process_alive` /
  `is_local_pid` / `reply_gen_call` / `reply_spawn_request` ops). No erly
  trait-surface gap surfaced.
- Whether DREAM's `MailboxEvent` delivery can reuse the existing per-slot drain
  registries (A7 socket delivery / ERLY-4 pg outbound) wholesale or needs a
  dedicated host-event channel -- decide against the spike.
- Reduction-charging granularity for host operations vs the K1 per-BIF declared
  cost model -- align with `docs/design/03-concurrency-run-loop.md` when built.
